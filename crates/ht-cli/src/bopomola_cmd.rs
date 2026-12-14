//! BopoMola 評測集 baseline 量測。
//!
//! 把 BopoMola（本機參考克隆 `/mnt/work/jc/ref/bopomola/eval`，repo 外、
//! 不進版控；HEAD `b310201`）的評測集
//! 餵進 `ht-eval` 的 `Converter` 介面，用目前 main 的引擎（`build-zh` 完整
//! 詞庫＋`build-zh-bigram/lm.bin`）量每集的正確率、oracle@N、平均候選排名與
//! OOV 比例。
//!
//! 指標定義（見 `scripts/eval/README.md`）：
//! * **正確率（top-1）**：候選第一項與正解相等（預設先套寬鬆對照，見
//!   [`ht_eval::Lenient`]；`--exact` 回到改動前的精確比對）。
//! * **top-5**：正解出現在前 5 個候選（歷史相容欄位）。
//! * **top-10**：正解出現在前 10 個候選；對齊 TSF 候選窗一頁 10 格。
//! * **oracle@N**：正解出現在前 N 個候選（N＝`--top`，預設 32）。
//! * **OOV 比例**：正解不在前 N 個候選（＝1－oracle@N）；這是「引擎在前 N
//!   名內無法讀到正解」的代理，不是「讀音不在詞庫」的嚴格 OOV。
//! * **平均候選排名**：正解在候選列表中的第一次出現位置（1 起算）的平均；
//!   只對有找到的案例計算，找不到案例另外計入 OOV。
//! * **CER**：Σ錯字數 ÷ Σ正解字數（`--rowstats` 的後兩欄），印成百分比，
//!   小數 2 位。
//!
//! 寬鬆對照的異體字表路徑讀 `HT_VARIANTS`（空字串等於沒設），預設是
//! `<共用資料根>/ref/bopomola/eval/variants.tsv`（由 `ht_testdata::shared_root`
//! 推出）。`--exact` 不讀表，評分回到改動前的精確比對。
//!
//! `--judge v2` 在寬鬆對照（L1）之後再套合法寫法表（L2，`forms.tsv`，路徑讀
//! `HT_FORMS`，預設 `<共用資料根>/ref/bopomola/eval/forms.tsv`）。`--accept <dir>`
//! 讀 `accept/*.tsv` 的逐列可接受答案（L3）：候選只要等於那一列任何一個可接受
//! 句子就算對。不給這兩個旗標時判準與輸出與加旗標前逐位元組相同。
//!
//! 硬性限制：
//! * `--data <詞庫>` 只給 `build-zh` 這類 unigram-only 詞庫時，會接上同層的
//!   `<詞庫>-bigram/lm.bin`（產品的 shipped 組合）；`build-zh-merged` 這種
//!   自帶 bigram 的資料包則直接用它的 `lm.bin`。
//! * `trap`／`daily`／`moedict` 的讀音由 `scripts/eval/bopomola-readings.py`
//!   用 BopoMola `to_syllables`（小麥注音詞庫，MIT）產生到本機快取
//!   `generated/`（已 gitignore）；快取不存在時該集跳過並提示。
//! * `dev/existing.txt` 的句子集合與 `trap`＋`daily` 完全相同（109＝109），但
//!   讀音標記不同；兩邊都評，重疊列為已知限制。
//! * 異體字表（`variants.tsv`，CC BY-ND）只在本機、不進版控。
//!
//! ## 調參與驗收切分
//!
//! `--split tune|holdout|all` 用固定的切分清單過濾題目（預設 `all`，不讀清單、
//! 輸出與加旗標前逐位元組相同）。切分按集合分層：每個集合用固定種子
//! [`HOLDOUT_SEED`] 對 case id 做 FNV-1a hash 再過 splitmix64 混雜排序，
//! 取前 20%（四捨五入）為 holdout。只用 FNV-1a 時，`daily/1`…`daily/9`
//! 這種連號 id 的 hash 會群聚、整段落進同一邊；splitmix64 把低位元打散。
//! 清單放在評測根的 `split/`：
//!
//! * `split/holdout.txt`：CC0 集合的 id，repo 內有一份
//!   (`testdata/eval/bopomola/split/holdout.txt`)，`prepare-root.sh` 會複製到根。
//! * `split/holdout-nd.txt`：`moedict`／`sw` 這些 CC BY-ND 集合的 id，只在本機、
//!   不進版控（與 `variants.tsv` 同原則）。
//!
//! 用 `ht-cli bench --write-split <dir>` 產生清單；流程見
//! `scripts/eval/README.md` 與 `scripts/eval/holdout.sh`。

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::cli::CliError;
use crate::{converter::ZhConverter, data};
use ht_core::zh::select::SelectOptions;

/// 保留集（holdout）切分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Split {
    /// 全部題目；預設值，輸出與沒有 `--split` 之前完全相同。
    #[default]
    All,
    /// 調參用的 80%。
    Tune,
    /// 只在驗收時跑的 20%；調參時不看。
    Holdout,
}

impl Split {
    /// 解析 `--split` 的值；大小寫敏感。
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "all" => Some(Self::All),
            "tune" => Some(Self::Tune),
            "holdout" => Some(Self::Holdout),
            _ => None,
        }
    }

    /// 命令列字串。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Tune => "tune",
            Self::Holdout => "holdout",
        }
    }

    /// 是否需要切分清單。
    fn filters(self) -> bool {
        self != Self::All
    }
}

/// 切分用的固定種子；改種子等於換一份 holdout，不可與舊結果直接比較。
pub const HOLDOUT_SEED: u64 = 20261212;

/// holdout 比例（百分比）。
const HOLDOUT_PERCENT: usize = 20;

/// 清單目錄（相對於評測根）。
const SPLIT_DIR: &str = "split";

/// CC0 集合的切分清單檔名（進版控）。
const SPLIT_PUBLIC_FILE: &str = "holdout.txt";

/// CC BY-ND 集合的切分清單檔名（只留本機）。
const SPLIT_ND_FILE: &str = "holdout-nd.txt";

/// 判準版本：`v1` 是寬鬆對照（預設），`v2` 加上合法寫法表。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JudgeVersion {
    /// 寬鬆對照（單字對照＋異體字表）；預設值。
    #[default]
    V1,
    /// 寬鬆對照＋合法寫法表（L2）；`--accept` 再疊 L3。
    V2,
}

impl JudgeVersion {
    /// 解析 `--judge` 的值；大小寫敏感。
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "v1" => Some(Self::V1),
            "v2" => Some(Self::V2),
            _ => None,
        }
    }

    /// 命令列字串。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V2 => "v2",
        }
    }

    /// 是否需要讀合法寫法表。
    fn needs_forms(self) -> bool {
        self == Self::V2
    }
}

/// baseline 量測選項。
pub struct BopomolaOptions {
    /// 評測集根目錄；未指定時用 `<repo>/testdata/eval/bopomola`。
    pub root: Option<PathBuf>,
    /// 直接讀單一管線格式檔（`前文|句子|讀音`）；集合名稱＝檔名 stem。
    /// 與 `root`、`write_split`、`split`（非預設）互斥；未指定時跑 [`SETS`] 的固定集合。
    ///
    /// 與 `--root` 不同：`--file` 要求每列都有句子與讀音（3 欄），缺欄或
    /// 欄位數不對的列是**錯誤**（不靜默跳過），避免評測分母無聲漂移。
    pub file: Option<PathBuf>,
    /// 注音二進位資料包目錄；未指定時依序找 `<資料根>/build-zh` 與 golden 固定詞庫。
    /// 同層有 `<目錄>-bigram/lm.bin` 時會接上它（見 [`data::load_zh_bin_pack`]）。
    pub data: Option<PathBuf>,
    /// 取幾個候選；oracle 與平均候選排名用這個深度。
    pub top: usize,
    /// 輸出 JSON 而非表格。
    pub json: bool,
    /// 把逐題候選清單與正解排名寫成 JSON 檔；評測工具用，不影響一般輸出。
    pub cases: Option<PathBuf>,
    /// 把逐列統計寫成 rowstats 檔（`列號\t對錯\t錯字數\t正解字數`）。
    pub rowstats: Option<PathBuf>,
    /// 用精確比對（改動前的行為）；不加時預設寬鬆對照。
    pub exact: bool,
    /// 判準版本：`v1`（預設）／`v2`。
    pub judge: JudgeVersion,
    /// 逐列可接受答案的目錄（`accept/*.tsv`）；未指定時不讀。
    pub accept: Option<PathBuf>,
    /// 切分：`all`（預設）／`tune`／`holdout`。
    pub split: Split,
    /// 產生切分清單到這個目錄，而不是評測；只需要 `--root`。
    pub write_split: Option<PathBuf>,
    /// 啟用注音選字（zh-select）重排；baseline 預設關閉。
    pub select_model: bool,
    /// 選字模型前文：送已 commit 左文尾端幾個字；`0`＝不送（預設）。
    pub select_context: usize,
    /// 選字模型只重排前幾名；`0`＝全部（預設）。
    pub select_gate: usize,
    /// 量測每題 `nbest` 的延遲並在報表多印 p50／p95。
    pub latency: bool,
}

/// 一個評測集的載入方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Loader {
    /// 管線格式 `前文|句子[|讀音]`。
    Pipe,
    /// 學習回歸 `learn/cases.tsv`（Tab 分隔 5 欄）。
    Learn,
}

/// 一個評測集的規格。
pub(crate) struct SetSpec {
    /// 顯示名稱。
    pub(crate) name: &'static str,
    /// 相對根目錄的路徑。
    pub(crate) rel: &'static str,
    /// 載入方式。
    pub(crate) loader: Loader,
    /// `true`＝已收進 repo 的 CC0 檔，缺少時報錯；`false`＝本機快取，缺少時跳過。
    pub(crate) required: bool,
    /// `true`＝題目本身 CC0，case id 清單可以進版控；`false`＝CC BY-ND 或授權未明，
    /// id 清單只留本機。
    pub(crate) public_ids: bool,
}

/// 要評的集合。`dev`／`probe/s2r-probe`／`learn` 是已收進 repo 的 CC0 檔（缺少報錯）；
/// `sw/sensitive-reading` 與 `trap`／`daily`／`moedict` 是本機取得／快取（缺少跳過並提示）。
pub(crate) const SETS: &[SetSpec] = &[
    SetSpec {
        name: "dev/user-typing",
        rel: "dev/user-typing.txt",
        loader: Loader::Pipe,
        required: true,
        public_ids: true,
    },
    SetSpec {
        name: "dev/user-reported",
        rel: "dev/user-reported.txt",
        loader: Loader::Pipe,
        required: true,
        public_ids: true,
    },
    SetSpec {
        name: "dev/existing",
        rel: "dev/existing.txt",
        loader: Loader::Pipe,
        required: true,
        public_ids: true,
    },
    SetSpec {
        name: "dev/homophones",
        rel: "dev/homophones.txt",
        loader: Loader::Pipe,
        required: true,
        public_ids: true,
    },
    SetSpec {
        name: "dev/oov",
        rel: "dev/oov.txt",
        loader: Loader::Pipe,
        required: true,
        public_ids: true,
    },
    SetSpec {
        name: "sw/sensitive-reading",
        rel: "sw/sensitive-reading.txt",
        loader: Loader::Pipe,
        required: false,
        public_ids: false,
    },
    SetSpec {
        name: "probe/s2r-probe",
        rel: "probe/s2r-probe.txt",
        loader: Loader::Pipe,
        required: true,
        public_ids: true,
    },
    SetSpec {
        name: "learn/cases",
        rel: "learn/cases.tsv",
        loader: Loader::Learn,
        required: true,
        public_ids: true,
    },
    SetSpec {
        name: "trap",
        rel: "generated/trap.readings",
        loader: Loader::Pipe,
        required: false,
        public_ids: true,
    },
    SetSpec {
        name: "daily",
        rel: "generated/daily.readings",
        loader: Loader::Pipe,
        required: false,
        public_ids: true,
    },
    SetSpec {
        name: "moedict",
        rel: "generated/moedict.readings",
        loader: Loader::Pipe,
        required: false,
        public_ids: false,
    },
];

/// 一個集合的量測結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SetResult {
    /// 集合名稱。
    name: String,
    /// 實際評測的案例數（有讀音的列）。
    n: usize,
    /// 因沒有讀音而跳過的列數。
    skipped: usize,
    /// top-1 命中數。
    top1: usize,
    /// top-5 命中數。
    top5: usize,
    /// top-10 命中數；對齊候選窗第一頁 10 格。
    top10: usize,
    /// oracle@N 命中數。
    oracle: usize,
    /// OOV（正解不在前 N 名）數。
    oov: usize,
    /// 有找到正解的案例中，排名總和。
    rank_sum: usize,
    /// 有找到正解的案例數。
    rank_found: usize,
    /// 錯字數總和（rowstats 的錯字欄，判準下算對的列是 0）。
    errors: u64,
    /// 正解字數總和（rowstats 的正解字數欄）。
    gold_len: u64,
    /// 有可接受答案的列數（只有 `--accept` 才非 0）。
    accept_rows: usize,
    /// 只靠可接受答案才算對的 top-1 數。
    accept_top1: usize,
}

/// 逐題評測明細；`--cases` 用，記錄完整候選清單與正解排名。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CaseDetail {
    /// 集合名稱。
    set: String,
    /// 題目識別碼。
    id: String,
    /// 前文；可空。
    context: String,
    /// 實際送進轉換器的讀音。
    reading: String,
    /// 正解。
    expected: String,
    /// 其他可接受答案（目前 BopoMola 載入器沒有這個欄位，恆為空）。
    accept: Vec<String>,
    /// 正解在候選清單中的排名（1 起算）；`None` 表示不在清單裡。
    rank: Option<usize>,
    /// 完整候選清單（深度為 `--top`）。
    candidates: Vec<(String, i32)>,
}

impl SetResult {
    /// top-1 命中率。
    fn top1_rate(&self) -> f64 {
        ratio(self.top1, self.n)
    }
    /// top-5 命中率。
    fn top5_rate(&self) -> f64 {
        ratio(self.top5, self.n)
    }
    /// top-10 命中率。
    fn top10_rate(&self) -> f64 {
        ratio(self.top10, self.n)
    }
    /// oracle@N 命中率。
    fn oracle_rate(&self) -> f64 {
        ratio(self.oracle, self.n)
    }
    /// OOV 比例。
    fn oov_rate(&self) -> f64 {
        ratio(self.oov, self.n)
    }
    /// 平均候選排名；沒有找到任何正解時回傳 `None`。
    fn avg_rank(&self) -> Option<f64> {
        if self.rank_found == 0 {
            None
        } else {
            Some(self.rank_sum as f64 / self.rank_found as f64)
        }
    }
    /// 字元錯誤率：Σ錯字數 ÷ Σ正解字數；正解字數總和 0 時回傳 0。
    fn cer_rate(&self) -> f64 {
        if self.gold_len == 0 {
            0.0
        } else {
            self.errors as f64 / self.gold_len as f64
        }
    }
}

/// 一列的判準：預設寬鬆對照，`--exact` 時精確比對，`--judge v2` 再加 forms。
#[derive(Clone, Copy)]
pub(crate) enum Judge<'a> {
    /// 候選與正解原字串相等。
    Exact,
    /// 候選與正解各套一次寬鬆對照再比。
    Lenient(&'a ht_eval::Lenient),
    /// 寬鬆對照之後再套合法寫法表（判準 v2 的 L2）。
    LenientForms(&'a ht_eval::Lenient, &'a ht_eval::Forms),
}

impl Judge<'_> {
    /// 在判準下的正規化結果；每個候選與可接受答案都跟它比。
    ///
    /// `reading` 是這一列的讀音：forms 的單字對要看該位置的讀音。
    pub(crate) fn normalize(&self, text: &str, reading: &str) -> String {
        match self {
            Self::Exact => text.to_string(),
            Self::Lenient(lenient) => lenient.apply(text),
            Self::LenientForms(lenient, forms) => forms.apply(&lenient.apply(text), reading),
        }
    }

    /// 正解在判準下的正規化結果。
    pub(crate) fn want(&self, reference: &str, reading: &str) -> String {
        self.normalize(reference, reading)
    }

    /// 候選是否符合正規化後的正解。
    pub(crate) fn matches(&self, candidate: &str, want: &str, reading: &str) -> bool {
        self.normalize(candidate, reading) == want
    }
}

/// 寬鬆對照表的路徑：`HT_VARIANTS`（空字串等於沒設）優先，否則
/// `<共用資料根>/ref/bopomola/eval/variants.tsv`。
pub(crate) fn resolve_variants_path(env: Option<OsString>) -> Result<PathBuf, CliError> {
    resolve_eval_table_path(env, "variants.tsv", "HT_VARIANTS")
}

/// 合法寫法表的路徑：`HT_FORMS`（空字串等於沒設）優先，否則
/// `<共用資料根>/ref/bopomola/eval/forms.tsv`。
pub(crate) fn resolve_forms_path(env: Option<OsString>) -> Result<PathBuf, CliError> {
    resolve_eval_table_path(env, "forms.tsv", "HT_FORMS")
}

/// BopoMola 評測表的共用路徑解析：環境變數優先，否則由共用資料根推出。
fn resolve_eval_table_path(
    env: Option<OsString>,
    file: &str,
    variable: &str,
) -> Result<PathBuf, CliError> {
    if let Some(value) = env.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(value));
    }
    let root = ht_testdata::shared_root().ok_or_else(|| {
        CliError::eval(format!(
            "找不到共用資料根，無法定位 {file}；請設定 {variable}"
        ))
    })?;
    Ok(root.join("ref").join("bopomola").join("eval").join(file))
}

/// 比例；分母 0 回傳 0。
fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

/// 切分 hash：FNV-1a 64 先混入種子（小端序）與 case id，再過 splitmix64
/// finalizer。FNV-1a 對連號 id（`daily/1`…`daily/9`）的輸出高度相關，
/// 直接排序會讓整段連號落進同一邊（舊清單 daily 恰好是 1–9）；splitmix64
/// 的乘法與 xor-shift 把差異擴散到全部位元，排序才接近均勻。
fn holdout_hash(seed: u64, id: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in seed
        .to_le_bytes()
        .into_iter()
        .chain(id.as_bytes().iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    splitmix64(hash)
}

/// splitmix64 finalizer（Stafford mix13 變體的常數）。
fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// 一個集合要放進 holdout 的題數：`n × 20%`，四捨五入（`n=1151` 時約 231）。
fn holdout_count(n: usize) -> usize {
    (n * HOLDOUT_PERCENT + 50) / 100
}

/// 依 [`HOLDOUT_SEED`] 的 hash 排序取前 [`holdout_count`] 個 id。
///
/// 用 `(hash, id)` 排序讓碰撞也有穩定順序；不依賴檔案順序或時間。
fn select_holdout(ids: &[String]) -> Vec<String> {
    let want = holdout_count(ids.len());
    let mut ranked: Vec<(u64, &str)> = ids
        .iter()
        .map(|id| (holdout_hash(HOLDOUT_SEED, id), id.as_str()))
        .collect();
    ranked.sort_unstable();
    ranked
        .into_iter()
        .take(want)
        .map(|(_, id)| id.to_string())
        .collect()
}

/// 解析切分清單文字：略過空行與 `#` 註解；重複 id 是錯誤。
fn parse_split_ids(text: &str) -> Result<Vec<String>, CliError> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let id = line.trim();
        if id.is_empty() || id.starts_with('#') {
            continue;
        }
        if !seen.insert(id.to_string()) {
            return Err(CliError::eval(format!("切分清單有重複的 id：{id}")));
        }
        ids.push(id.to_string());
    }
    Ok(ids)
}

/// 產生清單檔內容；排序後一行一個 id，檔頭記錄種子與比例。
fn render_split_file(ids: &[String]) -> String {
    let mut sorted = ids.to_vec();
    sorted.sort();
    let mut text = format!(
        "# BopoMola holdout 切分；seed={HOLDOUT_SEED}，每集合取 {HOLDOUT_PERCENT}%（四捨五入），splitmix64 混雜。\n\
         # 由 `ht-cli bench --write-split` 產生，勿手改；用法見 scripts/eval/README.md。\n"
    );
    for id in sorted {
        text.push_str(&id);
        text.push('\n');
    }
    text
}

/// id 屬於哪個集合、該集合的 id 清單能不能進版控；不認得的 id 回傳 `None`。
fn set_public(id: &str) -> Option<bool> {
    SETS.iter()
        .find(|spec| {
            id.strip_prefix(spec.name)
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .map(|spec| spec.public_ids)
}

/// 讀一份切分清單；內容是 UTF-8，重複或空 id 由 [`parse_split_ids`] 處理。
fn read_split_file(path: &Path) -> Result<HashSet<String>, CliError> {
    let raw = std::fs::read(path)
        .map_err(|err| CliError::data(format!("讀取切分清單 {} 失敗：{err}", path.display())))?;
    let text = std::str::from_utf8(&raw)
        .map_err(|err| CliError::data(format!("{} 不是 UTF-8：{err}", path.display())))?;
    Ok(parse_split_ids(text)?.into_iter().collect())
}

/// 兩份切分清單：CC0 的 `holdout.txt`（進版控）與 BY-ND 的 `holdout-nd.txt`（只留本機）。
struct SplitLists {
    /// 進版控清單裡的 id；每個 id 的集合必須是 `public_ids = true`。
    public: HashSet<String>,
    /// 只留本機清單；檔案不存在時是 `None`。
    nd: Option<HashSet<String>>,
}

impl SplitLists {
    /// 兩份清單合起來的 holdout 集合。
    fn all(&self) -> HashSet<String> {
        let mut ids = self.public.clone();
        if let Some(nd) = &self.nd {
            ids.extend(nd.iter().cloned());
        }
        ids
    }
}

/// 讀評測根下的切分清單。CC0 清單是必要的；BY-ND 清單缺檔時由呼叫端依
/// 「實際載入了哪些 BY-ND 集合」決定是否報錯。
fn load_split_lists(root: &Path) -> Result<SplitLists, CliError> {
    let public_path = root.join(SPLIT_DIR).join(SPLIT_PUBLIC_FILE);
    if !public_path.is_file() {
        return Err(CliError::data(format!(
            "找不到切分清單 {}；先跑 `ht-cli bench --root <root> --write-split <root>/split`",
            public_path.display()
        )));
    }
    let public = read_split_file(&public_path)?;
    for id in &public {
        match set_public(id) {
            Some(true) => {}
            Some(false) => {
                return Err(CliError::data(format!(
                    "CC BY-ND 的 id {id} 不應出現在 {}；請放 {}",
                    public_path.display(),
                    SPLIT_ND_FILE
                )));
            }
            None => {
                return Err(CliError::data(format!(
                    "{} 有無法歸類的 id：{id}",
                    public_path.display()
                )));
            }
        }
    }
    let nd_path = root.join(SPLIT_DIR).join(SPLIT_ND_FILE);
    let nd = if nd_path.is_file() {
        let nd = read_split_file(&nd_path)?;
        for id in &nd {
            if set_public(id) != Some(false) {
                return Err(CliError::data(format!(
                    "{} 只放 CC BY-ND 集合的 id；{id} 不屬於其中",
                    nd_path.display()
                )));
            }
        }
        Some(nd)
    } else {
        None
    };
    Ok(SplitLists { public, nd })
}

/// 依切分保留題目：`tune` 留不在 holdout 清單的列，`holdout` 只留清單上的列。
fn retain_for_split(rows: &mut Vec<ht_eval::BopomolaRow>, holdout: &HashSet<String>, split: Split) {
    rows.retain(|row| holdout.contains(&row.id) == (split == Split::Holdout));
}

/// id 的集合名稱；由 [`SETS`] 的最長前綴決定。
fn set_name(id: &str) -> Option<&'static str> {
    SETS.iter()
        .filter(|spec| {
            id.strip_prefix(spec.name)
                .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|spec| spec.name.len())
        .map(|spec| spec.name)
}

/// 把切分清單寫進 `dir`，並印出每集的分配與兩個檔案的 SHA-256。
fn write_split_lists(dir: &Path, root: &Path, out: &mut dyn Write) -> Result<(), CliError> {
    let mut public = Vec::new();
    let mut nd = Vec::new();
    let mut table = Vec::new();
    for spec in SETS {
        let Some(loaded) = load_rows(root, spec)? else {
            continue;
        };
        let ids: Vec<String> = loaded.rows.into_iter().map(|row| row.id).collect();
        let holdout = select_holdout(&ids);
        table.push((spec.name, ids.len(), holdout.len(), spec.public_ids));
        if spec.public_ids {
            public.extend(holdout);
        } else {
            nd.extend(holdout);
        }
    }
    let total: usize = table.iter().map(|(_, n, _, _)| n).sum();
    if total == 0 {
        return Err(CliError::data(
            "沒有可切分的題目；--root 指錯或資料不完整".to_string(),
        ));
    }
    std::fs::create_dir_all(dir)
        .map_err(|err| CliError::data(format!("建立 {} 失敗：{err}", dir.display())))?;
    let public_path = dir.join(SPLIT_PUBLIC_FILE);
    let nd_path = dir.join(SPLIT_ND_FILE);
    let public_sha = write_split_file(&public_path, &public)?;
    let nd_sha = write_split_file(&nd_path, &nd)?;

    writeln!(
        out,
        "切分：seed={HOLDOUT_SEED}，每集合取 {HOLDOUT_PERCENT}%（四捨五入）為 holdout"
    )?;
    writeln!(
        out,
        "{:<22} {:>4} {:>8} {:>6} 授權",
        "集合", "n", "holdout", "tune"
    )?;
    for (name, n, holdout, public_ids) in &table {
        writeln!(
            out,
            "{name:<22} {n:>4} {holdout:>8} {:>6} {}",
            n - holdout,
            if *public_ids {
                "CC0"
            } else {
                "BY-ND（本機）"
            }
        )?;
    }
    writeln!(
        out,
        "{:<22} {:>4} {:>8} {:>6}",
        "總計",
        total,
        public.len() + nd.len(),
        total - public.len() - nd.len()
    )?;
    writeln!(
        out,
        "寫入 {}（{} 題，CC0，進版控）sha256 {public_sha}",
        public_path.display(),
        public.len()
    )?;
    writeln!(
        out,
        "寫入 {}（{} 題，CC BY-ND／本機，不進版控）sha256 {nd_sha}",
        nd_path.display(),
        nd.len()
    )?;
    Ok(())
}

/// 寫一份清單並回傳內容的 SHA-256。
fn write_split_file(path: &Path, ids: &[String]) -> Result<String, CliError> {
    let text = render_split_file(ids);
    std::fs::write(path, &text)
        .map_err(|err| CliError::data(format!("寫入 {} 失敗：{err}", path.display())))?;
    Ok(ht_eval::sha256_hex(text.as_bytes()))
}

/// 解析評測集根目錄；未指定時用 repo 的 `testdata/eval/bopomola`。
pub(crate) fn resolve_root(root: &Option<PathBuf>) -> Result<PathBuf, CliError> {
    match root {
        Some(path) => {
            if !path.is_dir() {
                return Err(CliError::data(format!(
                    "找不到評測集根目錄：{}",
                    path.display()
                )));
            }
            Ok(path.clone())
        }
        None => {
            let repo = ht_testdata::repo_testdata().join("eval").join("bopomola");
            if repo.is_dir() {
                Ok(repo)
            } else {
                Err(CliError::data(format!(
                    "找不到 BopoMola 評測集根目錄：{}（可用 --root 指定）",
                    repo.display()
                )))
            }
        }
    }
}

/// 一個集合載入後的列，以及（只有管線格式有的）每列原文。
pub(crate) struct SetRows {
    /// 已補識別碼的列。
    pub(crate) rows: Vec<ht_eval::BopomolaRow>,
    /// 每列原文（不含換行），順序與 `rows` 相同；`learn` 格式沒有。
    pub(crate) lines: Option<Vec<String>>,
}

/// 載入一個集合的列；本機快取缺少時回傳 `None`（`required` 的集合缺少時報錯）。
pub(crate) fn load_rows(
    root: &std::path::Path,
    spec: &SetSpec,
) -> Result<Option<SetRows>, CliError> {
    let path = root.join(spec.rel);
    if !path.is_file() {
        if spec.required {
            return Err(CliError::data(format!(
                "缺少已收進 repo 的 {}：{}",
                spec.name,
                path.display()
            )));
        }
        eprintln!(
            "提示：{name} 的資料檔 {path} 不存在，跳過；產生／取得方式見 scripts/eval/README.md",
            name = spec.name,
            path = path.display()
        );
        return Ok(None);
    }
    let loaded = match spec.loader {
        Loader::Pipe => {
            let pairs = ht_eval::load_pipe_with_lines(&path, spec.name)
                .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", path.display())))?;
            let (rows, lines): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
            SetRows {
                rows,
                lines: Some(lines),
            }
        }
        Loader::Learn => SetRows {
            rows: ht_eval::load_learn(&path, spec.name)
                .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", path.display())))?,
            lines: None,
        },
    };
    Ok(Some(loaded))
}

/// 讀取 `--file` 的單一管線格式檔（`前文|句子|讀音`），回傳（集合名稱、列）。
///
/// 集合名稱是檔名 stem（`fresh.tsv` → `fresh`）。`#` 註解與空行略過；其餘每列
/// 必須是 3 欄且句子、讀音非空——缺欄、欄位數不對、句子或讀音是空的都是
/// **錯誤**（帶檔名與行號），不靜默跳過，避免評測分母無聲漂移。
fn load_file_set(path: &std::path::Path) -> Result<(String, Vec<ht_eval::BopomolaRow>), CliError> {
    if !path.is_file() {
        return Err(CliError::data(format!(
            "找不到 --file 指定的檔案：{}",
            path.display()
        )));
    }
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_string)
        .ok_or_else(|| CliError::data(format!("無法從檔名取集合名稱：{}", path.display())))?;
    let raw = std::fs::read_to_string(path)
        .map_err(|err| CliError::data(format!("讀取 {} 失敗：{err}", path.display())))?;
    let mut rows = Vec::new();
    for (index, line) in raw.lines().enumerate() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let lineno = index + 1;
        let Some(mut row) = ht_eval::BopomolaRow::parse_pipe(line) else {
            return Err(CliError::eval(format!(
                "{} 第 {} 行不是合法的「前文|句子|讀音」（欄位數不對）：{line:?}",
                path.display(),
                lineno
            )));
        };
        if row.sentence.is_empty() {
            return Err(CliError::eval(format!(
                "{} 第 {} 行句子是空的：{line:?}",
                path.display(),
                lineno
            )));
        }
        match &row.reading {
            Some(reading) if !reading.trim().is_empty() => {}
            _ => {
                return Err(CliError::eval(format!(
                    "{} 第 {} 行缺讀音欄（需要 前文|句子|讀音 三欄）：{line:?}",
                    path.display(),
                    lineno
                )));
            }
        }
        row = row.with_id(&name, rows.len());
        rows.push(row);
    }
    if rows.is_empty() {
        return Err(CliError::eval(format!("{} 沒有可評分的列", path.display())));
    }
    Ok((name, rows))
}

/// 一個集合的逐列可接受答案檔（`accept/<集合>.tsv`）。
struct AcceptSet {
    /// 對應的集合名稱（[`SETS`] 的 `name`）。
    set: &'static str,
    /// 檔案路徑（錯誤訊息用）。
    path: PathBuf,
    /// 解析後的行。
    entries: Vec<ht_eval::AcceptEntry>,
}

/// 讀 `--accept <dir>` 下的 `*.tsv`；`*.doubt.tsv` 是另一種格式，略過。
///
/// 檔名（去掉 `.tsv`）對應 [`SETS`] 名稱的最後一段：`user-typing.tsv` 對到
/// `dev/user-typing`。對不上任何集合的檔案（例如 dev302）不在這次評測範圍，
/// 忽略並在 stderr 提示；檔名對不上不是錯誤，因為各集合的檔可以並存。
fn load_accept_sets(dir: &Path) -> Result<Vec<AcceptSet>, CliError> {
    if !dir.is_dir() {
        return Err(CliError::data(format!(
            "找不到可接受答案目錄：{}",
            dir.display()
        )));
    }
    let read = std::fs::read_dir(dir)
        .map_err(|err| CliError::data(format!("讀取 {} 失敗：{err}", dir.display())))?;
    let mut files = Vec::new();
    for entry in read {
        let entry =
            entry.map_err(|err| CliError::data(format!("讀取 {} 失敗：{err}", dir.display())))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("tsv") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if stem.ends_with(".doubt") {
            continue;
        }
        files.push((stem.to_string(), path));
    }
    files.sort();
    let mut sets = Vec::new();
    for (stem, path) in files {
        let Some(spec) = SETS
            .iter()
            .find(|spec| spec.name.rsplit('/').next() == Some(stem.as_str()))
        else {
            eprintln!(
                "提示：可接受答案 {} 不對應任何已定義集合，忽略",
                path.display()
            );
            continue;
        };
        let entries = ht_eval::load_accept(&path).map_err(|err| {
            CliError::eval(format!("讀取可接受答案 {} 失敗：{err}", path.display()))
        })?;
        sets.push(AcceptSet {
            set: spec.name,
            path,
            entries,
        });
    }
    Ok(sets)
}

/// 核對一個集合的可接受答案：列號要在題庫裡，原文 SHA-256 要對得上。
///
/// 回傳 `id → 可接受句子`（同一列多句）。題庫改過（列號或內容變了）就報錯，
/// 不讓舊的清單悄悄套在新題庫上。
fn accept_for_set(
    set: &AcceptSet,
    rows: &[ht_eval::BopomolaRow],
    lines: Option<&[String]>,
) -> Result<std::collections::HashMap<String, Vec<String>>, CliError> {
    let Some(lines) = lines else {
        return Err(CliError::eval(format!(
            "可接受答案 {} 只能套在管線格式集合；{} 的格式不支援",
            set.path.display(),
            set.set
        )));
    };
    let mut by_id: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for entry in &set.entries {
        if entry.row == 0 || entry.row > rows.len() {
            return Err(CliError::data(format!(
                "可接受答案 {} 第 {} 列不存在於集合 {}（共 {} 列）",
                set.path.display(),
                entry.row,
                set.set,
                rows.len()
            )));
        }
        let line = &lines[entry.row - 1];
        let sha = ht_eval::sha256_hex(line.as_bytes());
        if sha != entry.sha256 {
            return Err(CliError::data(format!(
                "可接受答案 {} 第 {} 列的 SHA-256 與題庫不符（題庫改過？）",
                set.path.display(),
                entry.row
            )));
        }
        by_id
            .entry(rows[entry.row - 1].id.clone())
            .or_default()
            .push(entry.sentence.clone());
    }
    Ok(by_id)
}

/// 跑完所有集合，輸出每集分數與總表。
pub fn run(options: &BopomolaOptions, out: &mut dyn Write) -> Result<(), CliError> {
    // --file：讀單一外部檔案；與 --root／--write-split／--split（非預設）互斥。
    if options.file.is_some() {
        if options.root.is_some() {
            return Err(CliError::Usage(
                "--file 與 --root 不能併用；--file 直接讀單一檔案".to_string(),
            ));
        }
        if options.write_split.is_some() {
            return Err(CliError::Usage(
                "--file 與 --write-split 不能併用".to_string(),
            ));
        }
        if options.split.filters() {
            return Err(CliError::Usage(
                "--file 與 --split 不能併用；外部檔案不切分".to_string(),
            ));
        }
    }
    // --file 時不需要評測集根目錄；無 --file 時照原順序解析（行為不變）。
    let root = if options.file.is_some() {
        None
    } else {
        Some(resolve_root(&options.root)?)
    };

    // 判準版本：`--exact` 是改動前的精確比對，不能和 v2 併用。
    if options.exact && options.judge.needs_forms() {
        return Err(CliError::Usage(
            "--exact 與 --judge v2 不能併用；v2 建立在寬鬆對照之上".to_string(),
        ));
    }
    if options.write_split.is_some() && (options.judge.needs_forms() || options.accept.is_some()) {
        return Err(CliError::Usage(
            "--write-split 只產生切分清單，不適用 --judge／--accept".to_string(),
        ));
    }

    // 產生切分清單時只需要題庫，不載入引擎資料。（--file 已保證沒有 write_split）
    if let Some(dir) = &options.write_split {
        let root = root.as_ref().unwrap();
        return write_split_lists(dir, root, out);
    }

    // 切分清單：只有 tune／holdout 才讀；all 完全不碰檔案。（--file 的 split 恆為 all）
    let splits = if options.split.filters() {
        Some(load_split_lists(root.as_ref().unwrap())?)
    } else {
        None
    };
    let holdout = splits.as_ref().map(SplitLists::all);
    let mut unseen: HashSet<String> = holdout.clone().unwrap_or_default();
    let mut loaded_sets: HashSet<&'static str> = HashSet::new();

    // 引擎資料：優先用資料根目錄的 build-zh（完整詞庫＋bigram LM），退回 golden 固定詞庫。
    let testdata = data::testdata_dir(None)?;
    let data_root = data::data_root(&testdata);
    let (resources, source) = match &options.data {
        Some(path) => {
            let (resources, bigram) = data::load_zh_bin_pack(path)?;
            let source = match bigram {
                Some(lm) => format!("--data {}（bigram：{}）", path.display(), lm.display()),
                None => format!("--data {}", path.display()),
            };
            (resources, source)
        }
        None => match data::load_zh_bin_from_root(&data_root)? {
            Some(resources) => (
                resources,
                format!("{}（build-zh＋bigram LM）", data_root.display()),
            ),
            None => {
                let golden = data::golden_dir(None)?.join("zh").join("data");
                eprintln!(
                    "警告：找不到 {}，退回 golden 固定詞庫（結果與完整引擎不同）",
                    data_root.display()
                );
                (
                    data::load_zh_resources(&golden)?,
                    format!("golden 固定詞庫 {}", golden.display()),
                )
            }
        },
    };
    // baseline 預設用純統計排序（不接神經重排），確保可重現；`--select-model on`
    // 才安裝 zh-select。模型目錄由 `HT_MODELS` 或 `--testdata` 上層 `models/` 決定。
    if options.select_model {
        if let Err(err) = data::install_select_model(None) {
            return Err(CliError::data(format!(
                "--select-model on 無法載入 zh-select：{err}"
            )));
        }
    } else {
        data::disable_select_model();
    }
    let converter = ZhConverter::new(resources).with_select_options(SelectOptions {
        context_chars: options.select_context,
        gate_top: options.select_gate,
    });

    // 判準：預設寬鬆對照；`--exact` 回到改動前的精確比對，不讀 variants 表。
    let lenient = if options.exact {
        None
    } else {
        let path = resolve_variants_path(std::env::var_os("HT_VARIANTS"))?;
        let table = ht_eval::Lenient::load(&path)
            .map_err(|err| CliError::eval(format!("載入寬鬆對照表失敗：{err}")))?;
        Some((path, table))
    };
    // `--judge v2`：在 L1 之後再讀合法寫法表；缺檔或壞行直接報錯，不退回 v1。
    let forms = if options.judge.needs_forms() {
        let path = resolve_forms_path(std::env::var_os("HT_FORMS"))?;
        let table = ht_eval::Forms::load(&path)
            .map_err(|err| CliError::eval(format!("載入合法寫法表失敗：{err}")))?;
        Some((path, table))
    } else {
        None
    };
    let judge = match (&lenient, &forms) {
        (Some((_, lenient)), Some((_, forms))) => Judge::LenientForms(lenient, forms),
        (Some((_, lenient)), None) => Judge::Lenient(lenient),
        (None, _) => Judge::Exact,
    };
    let judge_label = match (&lenient, &forms) {
        (Some((path, table)), Some((forms_path, forms))) => format!(
            "判準 v2＝寬鬆對照（{}，{} 組異體對）＋合法寫法表（{}，{} 詞對、{} 單字對；HT_VARIANTS／HT_FORMS 可覆寫）",
            path.display(),
            table.len(),
            forms_path.display(),
            forms.word_pairs(),
            forms.char_pairs()
        ),
        (Some((path, table)), None) => format!(
            "寬鬆對照（{}，{} 組異體對；HT_VARIANTS 可覆寫）",
            path.display(),
            table.len()
        ),
        (None, _) => "精確比對（--exact）".to_string(),
    };

    // 逐列可接受答案（L3）：--accept 給目錄才讀；對應的集合才生效。
    let accept_sets = match &options.accept {
        Some(dir) => load_accept_sets(dir)?,
        None => Vec::new(),
    };
    let mut accept_entries = 0usize;
    let mut accept_rows = 0usize;

    let mut results = Vec::new();
    let mut details = Vec::new();
    let mut rowstats: Vec<(bool, String, String)> = Vec::new();
    let mut durations: Vec<f64> = Vec::new();

    if let Some(path) = &options.file {
        // `--file`：單一外部檔案；集合名稱＝檔名 stem。
        if !accept_sets.is_empty() {
            return Err(CliError::Usage(
                "--file 與 --accept 不能併用；可接受答案檔依集合命名".to_string(),
            ));
        }
        let (name, rows) = load_file_set(path)?;
        let mut scorer = Scorer {
            judge,
            set: &name,
            collect: options.cases.is_some(),
            details: &mut details,
            rowstats: &mut rowstats,
        };
        let mut result = measure(&converter, &rows, options.top, &mut scorer, &mut durations);
        // `scorer.set` 借著 `name`；用 clone 賦值，不搬移 `name`。
        result.name = name.clone();
        results.push(result);
    } else {
        let root = root.unwrap();
        let mut scorer = Scorer {
            judge,
            set: "",
            collect: options.cases.is_some(),
            details: &mut details,
            rowstats: &mut rowstats,
        };
        for spec in SETS {
            let Some(loaded) = load_rows(&root, spec)? else {
                continue;
            };
            let SetRows { mut rows, lines } = loaded;
            loaded_sets.insert(spec.name);
            if let Some(set) = accept_sets.iter().find(|set| set.set == spec.name) {
                // 先驗證再切分：列號與 SHA-256 都對整份題庫，不受 --split 影響。
                let by_id = accept_for_set(set, &rows, lines.as_deref())?;
                accept_entries += set.entries.len();
                accept_rows += by_id.len();
                for row in &mut rows {
                    if let Some(sentences) = by_id.get(&row.id) {
                        row.accept = sentences.clone();
                    }
                }
            }
            if let Some(holdout) = &holdout {
                if !spec.public_ids && splits.as_ref().is_some_and(|lists| lists.nd.is_none()) {
                    return Err(CliError::data(format!(
                        "{} 是 CC BY-ND 集合，但缺少 {}；跑 `ht-cli bench --root <root> --write-split <root>/split`",
                        spec.name,
                        root.join(SPLIT_DIR).join(SPLIT_ND_FILE).display()
                    )));
                }
                for row in &rows {
                    unseen.remove(&row.id);
                }
                retain_for_split(&mut rows, holdout, options.split);
            }
            scorer.set = spec.name;
            let mut result = measure(&converter, &rows, options.top, &mut scorer, &mut durations);
            result.name = spec.name.to_string();
            results.push(result);
        }
    }
    // 清單裡的 id 若屬於這次實際載入的集合，就必須真的有這一題；漏掉代表
    // 清單與題庫不同步，及早報錯而不是悄悄少幾題。
    if let Some(id) = unseen
        .iter()
        .find(|id| set_name(id).is_some_and(|name| loaded_sets.contains(name)))
    {
        return Err(CliError::data(format!(
            "切分清單含不存在的題目：{id}；題庫換版後請重新產生切分"
        )));
    }

    if let Some(path) = &options.rowstats {
        std::fs::write(path, ht_eval::format_rowstats(&rowstats))
            .map_err(|err| CliError::eval(format!("寫入 {} 失敗：{err}", path.display())))?;
    }
    if let Some(path) = &options.cases {
        write_cases(path, &details)?;
    }

    // 只看有給 --accept 時才多印可接受答案的摘要，預設輸出逐位元組不變。
    let accept_summary = options
        .accept
        .as_ref()
        .map(|_| (accept_entries, accept_rows));

    let latency = options.latency.then(|| {
        (
            durations.len(),
            ht_eval::percentile(&durations, 50.0),
            ht_eval::percentile(&durations, 95.0),
        )
    });
    let meta = ReportMeta {
        top: options.top,
        source: &source,
        judge: &judge_label,
        judge_version: options.judge,
        exact: options.exact,
        accept: accept_summary,
        split: options.split,
        latency,
    };
    if options.json {
        write_json(&results, &meta, out)?;
    } else {
        write_table(&results, &meta, out)?;
    }
    Ok(())
}

/// 逐列計分的共用輸出與判準。
struct Scorer<'a, 'b> {
    /// 這一輪的判準。
    judge: Judge<'a>,
    /// 目前的集合名稱（`--cases` 的 `set` 欄）。
    set: &'a str,
    /// 是否收逐題明細。
    collect: bool,
    /// 逐題明細（`--cases`）。
    details: &'b mut Vec<CaseDetail>,
    /// rowstats 的列（對錯、選出的句子、正解）。
    rowstats: &'b mut Vec<(bool, String, String)>,
}

impl Scorer<'_, '_> {
    /// 對一列計分：候選清單（字面、成本）已由轉換器取得。
    ///
    /// 對錯、top-k、oracle 與排名都照判準；rowstats 的錯字數用選出的句子與
    /// 正解**原字串**算，對的列是 0。
    fn score(
        &mut self,
        result: &mut SetResult,
        row: &ht_eval::BopomolaRow,
        case: &ht_eval::EvalCase,
        ranked: &[(String, i32)],
    ) {
        result.n += 1;
        let reading = case.reading.as_str();
        let want = self.judge.want(&case.reference, reading);
        // L3：候選等於任何一個可接受句子也算對；可接受句子照同一個判準正規化。
        let accepted: Vec<String> = case
            .accept
            .iter()
            .map(|sentence| self.judge.want(sentence, reading))
            .collect();
        let matches = |surface: &str| {
            self.judge.matches(surface, &want, reading)
                || accepted
                    .iter()
                    .any(|alternative| self.judge.matches(surface, alternative, reading))
        };
        let found = ranked.iter().position(|(surface, _)| matches(surface));
        let first = ranked
            .first()
            .map(|(surface, _)| surface.clone())
            .unwrap_or_default();
        let ok = found == Some(0);
        let gold_at_top1 = self.judge.matches(&first, &want, reading);
        if !case.accept.is_empty() {
            result.accept_rows += 1;
        }
        if ok && !gold_at_top1 {
            result.accept_top1 += 1;
        }
        let (errors, gold_len) = ht_eval::row_stats(&first, &case.reference, ok);
        result.errors += u64::from(errors);
        result.gold_len += u64::from(gold_len);
        self.rowstats
            .push((ok, first.clone(), case.reference.clone()));

        if self.collect {
            self.details.push(CaseDetail {
                set: self.set.to_string(),
                id: case.id.clone(),
                context: row.context.clone(),
                reading: case.reading.clone(),
                expected: case.reference.clone(),
                accept: case.accept.clone(),
                rank: found.map(|position| position + 1),
                candidates: ranked.to_vec(),
            });
        }

        if ok {
            result.top1 += 1;
        }
        if ranked.iter().take(5).any(|(surface, _)| matches(surface)) {
            result.top5 += 1;
        }
        if ranked.iter().take(10).any(|(surface, _)| matches(surface)) {
            result.top10 += 1;
        }
        match found {
            Some(position) => {
                result.oracle += 1;
                // 第一次出現的位置（1 起算）。
                result.rank_sum += position + 1;
                result.rank_found += 1;
            }
            None => result.oov += 1,
        }
    }
}

/// 對一集的列逐題轉換並計指標；明細與 rowstats 由 [`Scorer`] 收集。
fn measure(
    converter: &ZhConverter,
    rows: &[ht_eval::BopomolaRow],
    top: usize,
    scorer: &mut Scorer<'_, '_>,
    durations: &mut Vec<f64>,
) -> SetResult {
    let mut result = SetResult::default();
    for row in rows {
        let Some(case) = row.to_eval_case() else {
            result.skipped += 1;
            continue;
        };
        // 前文只送已 commit 的左文（題庫的 `前文` 欄）；選字模型實際取幾個
        // 字由 `--select-context` 決定，`0` 表示不送。
        let started = std::time::Instant::now();
        let ranked: Vec<(String, i32)> = converter
            .nbest_with_context(&case.reading, top, &row.context)
            .into_iter()
            .map(|candidate| (candidate.surface, candidate.cost))
            .collect();
        durations.push(started.elapsed().as_secs_f64() * 1000.0);
        scorer.score(&mut result, row, &case, &ranked);
    }
    result
}

/// 把逐題明細寫成 JSON；欄位順序固定，方便 diff。
fn write_cases(path: &std::path::Path, details: &[CaseDetail]) -> Result<(), CliError> {
    let cases: Vec<serde_json::Value> = details
        .iter()
        .map(|detail| {
            serde_json::json!({
                "set": detail.set,
                "id": detail.id,
                "context": detail.context,
                "reading": detail.reading,
                "expected": detail.expected,
                "accept": detail.accept,
                "rank": detail.rank,
                "candidates": detail
                    .candidates
                    .iter()
                    .map(|(surface, cost)| serde_json::json!({
                        "surface": surface,
                        "cost": cost,
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    let text = serde_json::to_string_pretty(&cases)
        .map_err(|err| CliError::eval(format!("輸出逐題明細 JSON 失敗：{err}")))?;
    std::fs::write(path, text + "\n")
        .map_err(|err| CliError::eval(format!("寫入 {} 失敗：{err}", path.display())))?;
    Ok(())
}

/// 輸出共用的表頭資訊。
struct ReportMeta<'a> {
    /// oracle 深度（`--top`）。
    top: usize,
    /// 引擎資料來源說明。
    source: &'a str,
    /// 判準說明。
    judge: &'a str,
    /// 判準版本；只有 v2 會多印 `judge_version`。
    judge_version: JudgeVersion,
    /// 是否用精確比對（JSON 的 `exact` 欄位）。
    exact: bool,
    /// 可接受答案的（句數、列數）；沒給 `--accept` 時是 `None`。
    accept: Option<(usize, usize)>,
    /// 切分。
    split: Split,
    /// `--latency` 的（次數、p50、p95）；沒給時 `None`，輸出逐位元組不變。
    latency: Option<(usize, f64, f64)>,
}

/// 輸出表格。
fn write_table(
    results: &[SetResult],
    meta: &ReportMeta<'_>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let ReportMeta {
        top,
        source,
        judge,
        accept,
        split,
        ..
    } = *meta;
    writeln!(out, "BopoMola 評測集 baseline（引擎資料：{source}）")?;
    writeln!(out, "判準：{judge}")?;
    if let Some((entries, rows)) = accept {
        writeln!(out, "可接受答案：{rows} 列、{entries} 句（命中任一即算對）")?;
    }
    if split.filters() {
        let n: usize = results.iter().map(|result| result.n).sum();
        writeln!(out, "split: {} (n={n})", split.as_str())?;
    }
    writeln!(out, "指標：正確率＝top-1；oracle@{top}＝正解在前 {top} 名；OOV＝正解不在前 {top} 名；平均排名只對有找到的案例計算；CER＝Σ錯字數÷Σ正解字數")?;
    writeln!(out)?;
    writeln!(
        out,
        "{:<22} {:>4} {:>8} {:>8} {:>8} {:>10} {:>8} {:>9} {:>5} {:>8}",
        "集合", "n", "正確率", "top5", "top10", "oracle", "OOV", "平均排名", "跳過", "CER"
    )?;
    let mut total = SetResult::default();
    for result in results {
        writeln!(
            out,
            "{:<22} {:>4} {:>7.1}% {:>7.1}% {:>7.1}% {:>9.1}% {:>7.1}% {:>9} {:>5} {:>7.2}%",
            result.name,
            result.n,
            result.top1_rate() * 100.0,
            result.top5_rate() * 100.0,
            result.top10_rate() * 100.0,
            result.oracle_rate() * 100.0,
            result.oov_rate() * 100.0,
            match result.avg_rank() {
                Some(rank) => format!("{rank:.2}"),
                None => "—".to_string(),
            },
            result.skipped,
            result.cer_rate() * 100.0,
        )?;
        total.n += result.n;
        total.top1 += result.top1;
        total.top5 += result.top5;
        total.top10 += result.top10;
        total.oracle += result.oracle;
        total.oov += result.oov;
        total.rank_sum += result.rank_sum;
        total.rank_found += result.rank_found;
        total.skipped += result.skipped;
        total.errors += result.errors;
        total.gold_len += result.gold_len;
        total.accept_rows += result.accept_rows;
        total.accept_top1 += result.accept_top1;
    }
    if let Some((_, rows)) = accept {
        if rows > 0 {
            writeln!(
                out,
                "只靠可接受答案才算對的 top-1：{} 題（{} 列有可接受答案）",
                total.accept_top1, rows
            )?;
        }
    }
    writeln!(out)?;
    writeln!(
        out,
        "{:<22} {:>4} {:>7.1}% {:>7.1}% {:>7.1}% {:>9.1}% {:>7.1}% {:>9} {:>5} {:>7.2}%",
        "總計",
        total.n,
        total.top1_rate() * 100.0,
        total.top5_rate() * 100.0,
        total.top10_rate() * 100.0,
        total.oracle_rate() * 100.0,
        total.oov_rate() * 100.0,
        match total.avg_rank() {
            Some(rank) => format!("{rank:.2}"),
            None => "—".to_string(),
        },
        total.skipped,
        total.cer_rate() * 100.0,
    )?;
    if let Some((calls, p50, p95)) = meta.latency {
        writeln!(
            out,
            "nbest 延遲：{calls} 次，p50 {p50:.3} ms，p95 {p95:.3} ms"
        )?;
        if let Some(stats) = data::select_model_stats() {
            writeln!(
                out,
                "zh-select 推論：{} 次，p50 {:.3} ms，p95 {:.3} ms",
                stats.calls, stats.p50_ms, stats.p95_ms
            )?;
        }
    }
    Ok(())
}

/// 輸出 JSON。
///
/// `judge_version`、`accept` 只在非預設判準時出現；預設（v1、沒有 accept）的
/// 欄位與輸出跟加旗標前逐位元組相同。
fn write_json(
    results: &[SetResult],
    meta: &ReportMeta<'_>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let ReportMeta {
        top,
        source,
        judge,
        judge_version,
        exact,
        accept,
        split,
        latency,
    } = *meta;
    let mut total = SetResult::default();
    let mut sets = Vec::new();
    for result in results {
        let mut value = serde_json::json!({
            "name": result.name,
            "n": result.n,
            "skipped": result.skipped,
            "top1": result.top1,
            "top5": result.top5,
            "top10": result.top10,
            "oracle": result.oracle,
            "oov": result.oov,
            "top1_rate": result.top1_rate(),
            "top5_rate": result.top5_rate(),
            "top10_rate": result.top10_rate(),
            "oracle_rate": result.oracle_rate(),
            "oov_rate": result.oov_rate(),
            "avg_rank": result.avg_rank(),
            "errors": result.errors,
            "gold_len": result.gold_len,
            "cer": result.cer_rate(),
        });
        if accept.is_some() {
            value["accepted"] = serde_json::json!({
                "rows": result.accept_rows,
                "top1": result.accept_top1,
            });
        }
        sets.push(value);
        total.n += result.n;
        total.top1 += result.top1;
        total.top5 += result.top5;
        total.top10 += result.top10;
        total.oracle += result.oracle;
        total.oov += result.oov;
        total.rank_sum += result.rank_sum;
        total.rank_found += result.rank_found;
        total.skipped += result.skipped;
        total.errors += result.errors;
        total.gold_len += result.gold_len;
        total.accept_rows += result.accept_rows;
        total.accept_top1 += result.accept_top1;
    }
    let mut json = serde_json::json!({
        "source": source,
        "top": top,
        "judge": judge,
        "exact": exact,
        "sets": sets,
        "total": {
            "n": total.n,
            "top1_rate": total.top1_rate(),
            "top5_rate": total.top5_rate(),
            "top10_rate": total.top10_rate(),
            "oracle_rate": total.oracle_rate(),
            "oov_rate": total.oov_rate(),
            "avg_rank": total.avg_rank(),
            "errors": total.errors,
            "gold_len": total.gold_len,
            "cer": total.cer_rate(),
        },
    });
    if judge_version.needs_forms() {
        json["judge_version"] = serde_json::json!(judge_version.as_str());
    }
    if let Some((entries, rows)) = accept {
        json["accept"] = serde_json::json!({
            "entries": entries,
            "rows": rows,
            "top1": total.accept_top1,
        });
    }
    if split.filters() {
        json["split"] = serde_json::json!({
            "name": split.as_str(),
            "n": total.n,
        });
    }
    if let Some((calls, p50, p95)) = latency {
        json["latency"] = serde_json::json!({
            "calls": calls,
            "p50_ms": p50,
            "p95_ms": p95,
        });
    }
    writeln!(
        out,
        "{}",
        serde_json::to_string_pretty(&json).unwrap_or_default()
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已收進 repo 的 CC0 集合；路徑相對於 `testdata/eval/bopomola`。
    /// 列數為載入後的可評分列數（與 `measure` 的 `n` 一致）。
    const COMMITTED: &[(&str, &str, Loader, usize)] = &[
        ("dev/user-typing", "dev/user-typing.txt", Loader::Pipe, 76),
        (
            "dev/user-reported",
            "dev/user-reported.txt",
            Loader::Pipe,
            203,
        ),
        ("dev/existing", "dev/existing.txt", Loader::Pipe, 109),
        ("dev/homophones", "dev/homophones.txt", Loader::Pipe, 165),
        ("dev/oov", "dev/oov.txt", Loader::Pipe, 25),
        ("probe/s2r-probe", "probe/s2r-probe.txt", Loader::Pipe, 83),
        ("learn/cases", "learn/cases.tsv", Loader::Learn, 70),
    ];

    /// 載入一個已收進 repo 的集合；缺檔時跳過（回傳 `None`）。
    fn load_set(rel: &str, loader: Loader) -> Option<Vec<ht_eval::BopomolaRow>> {
        let path = ht_testdata::repo_testdata()
            .join("eval")
            .join("bopomola")
            .join(rel);
        if !path.is_file() {
            return None;
        }
        Some(match loader {
            Loader::Pipe => ht_eval::load_pipe(&path, rel).ok()?,
            Loader::Learn => ht_eval::load_learn(&path, rel).ok()?,
        })
    }

    #[test]
    fn committed_sets_load_with_expected_rows() {
        let mut checked = 0;
        for (name, rel, loader, expected) in COMMITTED {
            let Some(rows) = load_set(rel, *loader) else {
                panic!("缺少已收進 repo 的 {name}（{rel}）；repo 不完整");
            };
            assert_eq!(rows.len(), *expected, "{name} 的列數應為 {expected}");
            // 每一列都應有讀音（可評分）。
            for row in &rows {
                assert!(
                    row.to_eval_case().is_some(),
                    "{name} 的列 {} 缺少讀音",
                    row.id
                );
            }
            checked += 1;
        }
        assert_eq!(checked, COMMITTED.len(), "應載入全部已收進 repo 的集合");
    }

    /// 產品把 bigram 放在 `<詞庫>-bigram/lm.bin`；`--data` 指定的詞庫目錄
    /// 若同層有這個檔案，應接上它，否則 `build-zh` 的 unigram-only `lm.bin`
    /// 會被載入器直接拒絕。
    #[test]
    fn data_pack_attaches_sibling_bigram() {
        let root =
            std::env::temp_dir().join(format!("ht-cli-bopomola-sibling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pack = root.join("build-zh");
        let bigram = root.join("build-zh-bigram");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::create_dir_all(&bigram).unwrap();
        std::fs::write(bigram.join("lm.bin"), b"stub").unwrap();

        assert_eq!(
            data::sibling_bigram_lm(&pack),
            Some(bigram.join("lm.bin")),
            "同層的 <詞庫>-bigram/lm.bin 應被採用"
        );
        assert_eq!(
            data::sibling_bigram_lm(&bigram),
            None,
            "沒有 <詞庫>-bigram 同層目錄時不應猜測"
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 實際 shipped 的資料應載到 bigram；`--data build-zh` 要靠同層的
    /// `build-zh-bigram`。`build-zh-merged` 是 `zh-lexmerge` 的開發者產物，
    /// 不在 shipped 清單、也不進資料包：本機有就一併驗（用資料包自己的
    /// `lm.bin`），沒有就跳過，不該因它讓 CI 變紅。
    #[test]
    fn shipped_data_packs_load_with_bigram() {
        for rel in ["build-zh", "build-zh-merged"] {
            let Some(dir) = ht_testdata::path(rel) else {
                if rel == "build-zh-merged" {
                    ht_testdata::report_optional_missing(&format!("{rel}/lexicon.bin"));
                } else {
                    ht_testdata::report_missing(&format!("{rel}/lexicon.bin"));
                }
                continue;
            };
            let (resources, bigram) =
                data::load_zh_bin_pack(&dir).unwrap_or_else(|err| panic!("{rel} 載入失敗：{err}"));
            let count = resources.lm.as_ref().map(|lm| lm.bigrams()).unwrap_or(0);
            assert!(count > 0, "{rel} 應載到 bigram，實際 {count} 筆");
            if rel == "build-zh" {
                assert!(
                    bigram.is_some(),
                    "build-zh 應接上同層 build-zh-bigram/lm.bin"
                );
            }
        }
    }

    #[test]
    fn case_details_write_rank_and_candidates() {
        let path =
            std::env::temp_dir().join(format!("ht-cli-bopomola-cases-{}", std::process::id()));
        let detail = CaseDetail {
            set: "probe/s2r-probe".to_string(),
            id: "probe/s2r-probe/1".to_string(),
            context: String::new(),
            reading: "ㄨㄛˇ".to_string(),
            expected: "我".to_string(),
            accept: Vec::new(),
            rank: Some(2),
            candidates: vec![("你".to_string(), 10), ("我".to_string(), 20)],
        };
        write_cases(&path, &[detail]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value[0]["rank"], 2, "正解排名應寫成 1 起算的整數");
        assert_eq!(value[0]["reading"], "ㄨㄛˇ");
        assert_eq!(
            value[0]["candidates"][1]["surface"], "我",
            "候選清單應保持原本順序"
        );
        assert_eq!(value[0]["candidates"][1]["cost"], 20);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn generated_sets_skip_when_missing() {
        // 產生讀音是本機快取（gitignore）；不存在時應跳過而非報錯。
        let root = ht_testdata::repo_testdata().join("eval").join("bopomola");
        for rel in [
            "generated/trap.readings",
            "generated/daily.readings",
            "generated/moedict.readings",
        ] {
            let path = root.join(rel);
            if path.is_file() {
                let rows = ht_eval::load_pipe(&path, rel).expect("產生讀音檔應可解析");
                assert!(!rows.is_empty(), "{rel} 不應為空");
            }
        }
    }

    fn table(text: &str) -> ht_eval::Lenient {
        ht_eval::Lenient::parse(std::path::Path::new("variants-test.tsv"), text).unwrap()
    }

    fn forms(text: &str) -> ht_eval::Forms {
        ht_eval::Forms::parse(std::path::Path::new("forms-test.tsv"), text).unwrap()
    }

    fn row(sentence: &str) -> ht_eval::BopomolaRow {
        row_with(sentence, "ㄊㄚ")
    }

    fn row_with(sentence: &str, reading: &str) -> ht_eval::BopomolaRow {
        ht_eval::BopomolaRow {
            id: "t/1".to_string(),
            context: String::new(),
            sentence: sentence.to_string(),
            reading: Some(reading.to_string()),
            accept: Vec::new(),
        }
    }

    /// 對一列計分；候選成本固定 0（判準只看字面）。
    fn score(
        gold: &str,
        candidates: &[&str],
        judge: &Judge<'_>,
    ) -> (SetResult, Vec<(bool, String, String)>) {
        score_row(&row(gold), candidates, judge)
    }

    /// 用指定的列計分（讀音與可接受答案照列上的值）。
    fn score_row(
        row: &ht_eval::BopomolaRow,
        candidates: &[&str],
        judge: &Judge<'_>,
    ) -> (SetResult, Vec<(bool, String, String)>) {
        let case = row.to_eval_case().unwrap();
        let ranked: Vec<(String, i32)> = candidates
            .iter()
            .map(|surface| ((*surface).to_string(), 0))
            .collect();
        let mut result = SetResult::default();
        let mut details = Vec::new();
        let mut rowstats = Vec::new();
        let mut scorer = Scorer {
            judge: *judge,
            set: "t",
            collect: false,
            details: &mut details,
            rowstats: &mut rowstats,
        };
        scorer.score(&mut result, row, &case, &ranked);
        (result, rowstats)
    }

    #[test]
    fn lenient_char_map_counts_variant_as_correct() {
        let lenient = table("");
        let judge = Judge::Lenient(&lenient);
        let (result, rowstats) = score("她很好", &["他很好", "她很好"], &judge);
        assert_eq!(result.n, 1);
        assert_eq!(result.top1, 1);
        assert_eq!(result.oracle, 1);
        assert_eq!(
            rowstats,
            vec![(true, "他很好".to_string(), "她很好".to_string())]
        );
        assert_eq!(ht_eval::format_rowstats(&rowstats), "1\t1\t0\t3\n");
    }

    #[test]
    fn exact_judge_restores_precise_comparison() {
        let (result, rowstats) = score("她很好", &["他很好", "她很好"], &Judge::Exact);
        assert_eq!(result.top1, 0, "精確比對不算異體字");
        assert_eq!(result.top5, 1, "正解仍在候選清單裡");
        assert_eq!(result.oov, 0);
        assert_eq!(
            rowstats,
            vec![(false, "他很好".to_string(), "她很好".to_string())]
        );
        assert_eq!(ht_eval::format_rowstats(&rowstats), "1\t0\t1\t3\n");
    }

    #[test]
    fn lenient_uses_longest_variant_match() {
        let lenient = table("甲乙\t丙丁\n甲\t戊\n");
        let judge = Judge::Lenient(&lenient);
        let (result, rowstats) = score("他甲乙", &["她丙丁"], &judge);
        assert_eq!(result.top1, 1);
        assert!(rowstats[0].0);
        // 只有較短的甲→戊 可用時，字串不會等於正解。
        let (result, _) = score("他甲乙", &["他戊乙"], &judge);
        assert_eq!(result.top1, 0);
    }

    #[test]
    fn rank_and_windows_use_the_judge() {
        let lenient = table("");
        let judge = Judge::Lenient(&lenient);
        let (result, rowstats) = score("她很好", &["你", "他很好"], &judge);
        assert_eq!(result.top1, 0);
        assert_eq!(result.top5, 1);
        assert_eq!(result.top10, 1);
        assert_eq!(result.oracle, 1);
        assert_eq!(result.rank_sum, 2, "排名是第一次符合判準的位置");
        assert_eq!(result.rank_found, 1);
        assert_eq!(
            rowstats,
            vec![(false, "你".to_string(), "她很好".to_string())]
        );
        // 錯字數是選出的句子與正解原字串的距離。
        assert_eq!(ht_eval::format_rowstats(&rowstats), "1\t0\t3\t3\n");
    }

    #[test]
    fn cer_is_errors_over_gold_length() {
        let result = SetResult {
            errors: 3,
            gold_len: 5,
            ..SetResult::default()
        };
        assert!((result.cer_rate() - 0.6).abs() < 1e-12);
        let empty = SetResult::default();
        assert_eq!(empty.cer_rate(), 0.0);
    }

    #[test]
    fn table_and_json_report_judge_and_cer() {
        let result = SetResult {
            name: "t".to_string(),
            n: 2,
            top1: 1,
            errors: 2,
            gold_len: 4,
            ..SetResult::default()
        };
        let meta = ReportMeta {
            top: 32,
            source: "src",
            judge: "判準甲",
            judge_version: JudgeVersion::V1,
            exact: false,
            accept: None,
            split: Split::All,
            latency: None,
        };
        let mut table = Vec::new();
        write_table(std::slice::from_ref(&result), &meta, &mut table).unwrap();
        let table = String::from_utf8(table).unwrap();
        assert!(table.contains("判準：判準甲"), "{table}");
        assert!(table.contains("50.0%"), "{table}");
        assert!(table.contains("50.00%"), "CER 2÷4：{table}");

        let mut json = Vec::new();
        write_json(&[result], &meta, &mut json).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(value["judge"], "判準甲");
        assert_eq!(value["exact"], false);
        assert_eq!(value["sets"][0]["errors"], 2);
        assert_eq!(value["sets"][0]["gold_len"], 4);
        assert!((value["sets"][0]["cer"].as_f64().unwrap() - 0.5).abs() < 1e-12);
        assert!((value["total"]["cer"].as_f64().unwrap() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn split_parse_accepts_three_values() {
        assert_eq!(Split::parse("all"), Some(Split::All));
        assert_eq!(Split::parse("tune"), Some(Split::Tune));
        assert_eq!(Split::parse("holdout"), Some(Split::Holdout));
        assert_eq!(Split::parse("dev"), None);
        assert_eq!(Split::parse(""), None);
        // 大小寫敏感，避免手誤悄悄跑錯切分。
        assert_eq!(Split::parse("Holdout"), None);
        assert_eq!(Split::All.as_str(), "all");
        assert_eq!(Split::Tune.as_str(), "tune");
        assert_eq!(Split::Holdout.as_str(), "holdout");
    }

    #[test]
    fn holdout_count_rounds_to_nearest_percent() {
        assert_eq!(holdout_count(0), 0);
        assert_eq!(holdout_count(1), 0);
        assert_eq!(holdout_count(11), 2);
        assert_eq!(holdout_count(25), 5);
        assert_eq!(holdout_count(76), 15);
        assert_eq!(holdout_count(203), 41);
        assert_eq!(holdout_count(300), 60);
        // 1151 題的目標是約 231。
        assert_eq!(holdout_count(1151), 230);
    }

    fn ids(prefix: &str, n: usize) -> Vec<String> {
        (1..=n).map(|index| format!("{prefix}/{index}")).collect()
    }

    #[test]
    fn holdout_selection_is_deterministic() {
        let cases = ids("dev/existing", 109);
        let first = select_holdout(&cases);
        let second = select_holdout(&cases);
        assert_eq!(first, second, "同種子、同輸入應得到同一份清單");
        assert_eq!(first.len(), 22, "109 題取 20% 四捨五入是 22");
        // 清單是輸入的子集，沒有重複。
        let unique: std::collections::HashSet<&String> = first.iter().collect();
        assert_eq!(unique.len(), first.len());
        for id in &first {
            assert!(cases.contains(id), "{id} 不在輸入裡");
        }
    }

    #[test]
    fn holdout_selection_does_not_depend_on_input_order() {
        let mut cases = ids("daily", 45);
        let forward = select_holdout(&cases);
        cases.reverse();
        let reversed = select_holdout(&cases);
        let mut a = forward;
        let mut b = reversed;
        a.sort();
        b.sort();
        assert_eq!(a, b, "hash 排序不應受檔案順序影響");
    }

    #[test]
    fn tune_and_holdout_partition_all_rows() {
        let cases = ids("moedict", 300);
        let holdout = select_holdout(&cases);
        let flags: Vec<bool> = cases.iter().map(|id| holdout.contains(id)).collect();
        let holdout_n = flags.iter().filter(|flag| **flag).count();
        let tune_n = flags.iter().filter(|flag| !**flag).count();
        assert_eq!(holdout_n, 60);
        assert_eq!(tune_n, 240);
        assert_eq!(tune_n + holdout_n, cases.len(), "每題恰好落在一邊");
    }

    /// 分佈測試：連號 id 不能整段群聚。舊的純 FNV-1a 排序讓 daily 的
    /// holdout 恰好是 1–9、moedict 有 59 連號；splitmix64 混雜後每個
    /// 集合的最長連號與前段集中度都要在均勻抽樣的量級。
    #[test]
    fn holdout_selection_is_not_clustered_on_sequential_ids() {
        // (集合, n)：與 scripts/eval/README.md 的分配表相同。
        let sets = [
            ("dev/user-typing", 76),
            ("dev/user-reported", 203),
            ("dev/existing", 109),
            ("dev/homophones", 165),
            ("dev/oov", 25),
            ("probe/s2r-probe", 83),
            ("learn/cases", 70),
            ("trap", 64),
            ("daily", 45),
            ("moedict", 300),
        ];
        for (name, n) in sets {
            let selected = select_holdout(&ids(name, n));
            let mut numbers: Vec<usize> = selected
                .iter()
                .map(|id| {
                    id.rsplit('/')
                        .next()
                        .expect("id 有列號")
                        .parse()
                        .expect("列號是數字")
                })
                .collect();
            numbers.sort_unstable();
            // 最長連號：均勻抽 20% 時連號 6 以上已極不可能；舊 FNV 是 9–59。
            let mut longest = 1usize;
            let mut run = 1usize;
            for pair in numbers.windows(2) {
                run = if pair[1] == pair[0] + 1 { run + 1 } else { 1 };
                longest = longest.max(run);
            }
            assert!(
                longest <= 5,
                "{name}：holdout 最長連號 {longest}，分佈群聚：{numbers:?}"
            );
            // 前五分之一不能塞進超過一半的 holdout。
            let head = numbers.iter().filter(|&&value| value * 5 <= n).count();
            assert!(
                head * 2 <= numbers.len(),
                "{name}：holdout 有 {head}/{} 落在前五分之一，分佈群聚：{numbers:?}",
                numbers.len()
            );
            // 平均列號要在中段（均勻抽樣的期望是 (n+1)/2）。
            let mean = numbers.iter().sum::<usize>() as f64 / numbers.len() as f64;
            let expected = (n + 1) as f64 / 2.0;
            assert!(
                (mean - expected).abs() <= expected * 0.45,
                "{name}：holdout 平均列號 {mean:.1} 偏離期望 {expected:.1}：{numbers:?}"
            );
        }
        // 舊清單的招牌群聚：daily 不得再是 1–9。
        let daily = select_holdout(&ids("daily", 45));
        assert_ne!(daily.len(), 0, "daily holdout 不應為空");
        assert!(
            !daily
                .iter()
                .all(|id| { id.rsplit('/').next().unwrap().parse::<usize>().unwrap() <= 9 }),
            "daily holdout 又群聚在 1–9：{daily:?}"
        );
    }

    #[test]
    fn split_ids_skip_comments_blank_and_reject_duplicates() {
        let parsed = parse_split_ids("# 註解\n\ndev/oov/1\r\ntrap/3\n").unwrap();
        assert_eq!(parsed, vec!["dev/oov/1", "trap/3"]);
        let err = parse_split_ids("dev/oov/1\ndev/oov/1\n").unwrap_err();
        assert!(format!("{err}").contains("重複"), "{err}");
    }

    #[test]
    fn split_file_round_trips_through_render_and_parse() {
        let list = vec!["daily/1".to_string(), "probe/s2r-probe/9".to_string()];
        let text = render_split_file(&list);
        assert!(text.contains(&format!("seed={HOLDOUT_SEED}")), "{text}");
        assert_eq!(parse_split_ids(&text).unwrap(), list);
    }

    #[test]
    fn retain_for_split_keeps_complement() {
        let rows: Vec<ht_eval::BopomolaRow> = ids("probe/s2r-probe", 10)
            .into_iter()
            .map(|id| ht_eval::BopomolaRow {
                id,
                context: String::new(),
                sentence: "句子".to_string(),
                reading: Some("ㄨㄛˇ".to_string()),
                accept: Vec::new(),
            })
            .collect();
        let holdout: std::collections::HashSet<String> = ["probe/s2r-probe/2", "probe/s2r-probe/7"]
            .iter()
            .map(|id| (*id).to_string())
            .collect();
        let mut tune_rows = rows.clone();
        retain_for_split(&mut tune_rows, &holdout, Split::Tune);
        let mut holdout_rows = rows.clone();
        retain_for_split(&mut holdout_rows, &holdout, Split::Holdout);
        assert_eq!(tune_rows.len(), 8);
        assert_eq!(holdout_rows.len(), 2);
        assert_eq!(tune_rows.len() + holdout_rows.len(), rows.len());
        let mut merged: Vec<&str> = tune_rows
            .iter()
            .chain(holdout_rows.iter())
            .map(|row| row.id.as_str())
            .collect();
        merged.sort();
        let mut original: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        original.sort();
        assert_eq!(merged, original, "tune 與 holdout 合起來就是全部");
    }

    #[test]
    fn split_banner_only_appears_for_filtered_runs() {
        let result = SetResult {
            name: "t".to_string(),
            n: 10,
            top1: 5,
            ..SetResult::default()
        };
        let meta_all = ReportMeta {
            top: 32,
            source: "src",
            judge: "判準甲",
            judge_version: JudgeVersion::V1,
            exact: false,
            accept: None,
            split: Split::All,
            latency: None,
        };
        let mut all_table = Vec::new();
        write_table(std::slice::from_ref(&result), &meta_all, &mut all_table).unwrap();
        let all_table = String::from_utf8(all_table).unwrap();
        assert!(
            !all_table.contains("split:"),
            "拆分 all 的輸出必須與舊版相同：{all_table}"
        );

        let meta_holdout = ReportMeta {
            split: Split::Holdout,
            ..ReportMeta {
                top: 32,
                source: "src",
                judge: "判準甲",
                judge_version: JudgeVersion::V1,
                exact: false,
                accept: None,
                split: Split::All,
                latency: None,
            }
        };
        let mut holdout_table = Vec::new();
        write_table(
            std::slice::from_ref(&result),
            &meta_holdout,
            &mut holdout_table,
        )
        .unwrap();
        let holdout_table = String::from_utf8(holdout_table).unwrap();
        assert!(
            holdout_table.contains("split: holdout (n=10)"),
            "{holdout_table}"
        );

        let mut all_json = Vec::new();
        write_json(std::slice::from_ref(&result), &meta_all, &mut all_json).unwrap();
        let all_value: serde_json::Value = serde_json::from_slice(&all_json).unwrap();
        assert!(all_value.get("split").is_none(), "all 不應多出 split 欄位");

        let meta_tune = ReportMeta {
            split: Split::Tune,
            ..ReportMeta {
                top: 32,
                source: "src",
                judge: "判準甲",
                judge_version: JudgeVersion::V1,
                exact: false,
                accept: None,
                split: Split::All,
                latency: None,
            }
        };
        let mut tune_json = Vec::new();
        write_json(std::slice::from_ref(&result), &meta_tune, &mut tune_json).unwrap();
        let tune_value: serde_json::Value = serde_json::from_slice(&tune_json).unwrap();
        assert_eq!(tune_value["split"]["name"], "tune");
        assert_eq!(tune_value["split"]["n"], 10);
    }

    #[test]
    fn variants_path_honours_env_and_falls_back_to_shared_root() {
        use std::ffi::OsString;
        assert_eq!(
            resolve_variants_path(Some(OsString::from("/tmp/custom.tsv"))).unwrap(),
            PathBuf::from("/tmp/custom.tsv")
        );
        // 空字串等於沒設。
        assert_eq!(
            resolve_variants_path(None).ok(),
            resolve_variants_path(Some(OsString::new())).ok()
        );
        match ht_testdata::shared_root() {
            Some(root) => assert_eq!(
                resolve_variants_path(None).unwrap(),
                root.join("ref")
                    .join("bopomola")
                    .join("eval")
                    .join("variants.tsv")
            ),
            None => assert!(resolve_variants_path(None).is_err()),
        }
    }

    /// `--file` 測試用暫時目錄（唯一標籤避免同程序內互相碰撞）。
    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ht-cli-bopomola-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn file_set_reads_pipe_and_names_after_stem() {
        let dir = temp_dir("ft-ok");
        // 3 欄 前文|句子|讀音；# 註解與空行略過；id 從 1 起編。
        let path = dir.join("fresh-2026-12.tsv");
        std::fs::write(
            &path,
            "# 註解列\n\n|有關近日媒體報導|ㄧㄡˇ ㄍㄨㄢ ㄐㄧㄣˋ\n上下文|下稱健保署|ㄒㄧㄚˋ ㄔㄥ ㄐㄧㄢˋ ㄅㄠˇ ㄕㄨˇ\n",
        )
        .unwrap();
        let (name, rows) = load_file_set(&path).unwrap();
        assert_eq!(name, "fresh-2026-12", "集合名稱＝檔名 stem");
        assert_eq!(rows.len(), 2, "註解與空行略過");
        assert_eq!(rows[0].context, "");
        assert_eq!(rows[0].sentence, "有關近日媒體報導");
        assert_eq!(rows[0].reading.as_deref(), Some("ㄧㄡˇ ㄍㄨㄢ ㄐㄧㄣˋ"));
        assert_eq!(rows[0].id, "fresh-2026-12/1");
        assert_eq!(rows[1].context, "上下文");
        assert_eq!(rows[1].id, "fresh-2026-12/2");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_set_stem_handles_dots() {
        let dir = temp_dir("ft-dot");
        let path = dir.join("my.set.name.tsv");
        std::fs::write(&path, "|句子|ㄐㄨˋ\n").unwrap();
        let (name, _) = load_file_set(&path).unwrap();
        assert_eq!(name, "my.set.name", "stem 保留中間的點");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_set_rejects_bad_lines() {
        let dir = temp_dir("ft-bad");
        // 缺讀音欄（2 欄）。
        let path = dir.join("missing-reading.tsv");
        std::fs::write(&path, "|句子\n").unwrap();
        let err = load_file_set(&path).unwrap_err();
        assert!(err.to_string().contains("缺讀音欄"), "{err}");
        // 讀音欄是空的。
        let path = dir.join("empty-reading.tsv");
        std::fs::write(&path, "|句子|\n").unwrap();
        let err = load_file_set(&path).unwrap_err();
        assert!(err.to_string().contains("缺讀音欄"), "{err}");
        // 少於 2 欄（沒有 |）。
        let path = dir.join("fewer.tsv");
        std::fs::write(&path, "句子\n").unwrap();
        let err = load_file_set(&path).unwrap_err();
        assert!(err.to_string().contains("欄位數不對"), "{err}");
        // 多於 3 欄。
        let path = dir.join("more.tsv");
        std::fs::write(&path, "a|b|c|d\n").unwrap();
        let err = load_file_set(&path).unwrap_err();
        assert!(err.to_string().contains("欄位數不對"), "{err}");
        // 句子是空的。
        let path = dir.join("empty-sentence.tsv");
        std::fs::write(&path, "||ㄐㄨˋ\n").unwrap();
        let err = load_file_set(&path).unwrap_err();
        assert!(err.to_string().contains("句子是空的"), "{err}");
        // 錯誤訊息含行號。
        let path = dir.join("lineno.tsv");
        std::fs::write(&path, "|好|ㄏㄠˇ\n|壞\n").unwrap();
        let err = load_file_set(&path).unwrap_err();
        assert!(err.to_string().contains("第 2 行"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_set_missing_file_and_empty() {
        let dir = temp_dir("ft-empty");
        // 檔案不存在。
        let err = load_file_set(&dir.join("nope.tsv")).unwrap_err();
        assert!(err.to_string().contains("找不到"), "{err}");
        // 只有註解與空行 → 沒有可評分的列。
        let path = dir.join("only-comments.tsv");
        std::fs::write(&path, "# 只有註解\n\n").unwrap();
        let err = load_file_set(&path).unwrap_err();
        assert!(err.to_string().contains("沒有可評分的列"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn judge_v2_forms_turn_wrong_into_right() {
        let lenient = table("");
        let v1 = Judge::Lenient(&lenient);
        let forms = forms("word\t姐姐\t姊姊\n");
        let v2 = Judge::LenientForms(&lenient, &forms);
        // v1 只看異體字：「姊姊」與「姐姐」不同。
        let (result, _) = score("姐姐", &["姊姊"], &v1);
        assert_eq!(result.top1, 0);
        // v2 多一層合法寫法表之後算對。
        let (result, rowstats) = score("姐姐", &["姊姊"], &v2);
        assert_eq!(result.top1, 1);
        assert_eq!(result.oracle, 1);
        assert!(rowstats[0].0);
    }

    #[test]
    fn judge_v2_applies_lenient_before_forms() {
        // forms 的詞對寫法含 L1（異體字表）之後的字；先套 L1 才比得到。
        let lenient = table("子丑\t子寅\n");
        let forms = forms("word\t子寅\t乙丙\n");
        let v2 = Judge::LenientForms(&lenient, &forms);
        let (result, _) = score("子丑", &["乙丙"], &v2);
        assert_eq!(result.top1, 1);
        // 沒有異體字表時同一組候選不算對（順序可觀察）。
        let (result, _) = score("子丑", &["乙丙"], &Judge::LenientForms(&table(""), &forms));
        assert_eq!(result.top1, 0);
    }

    #[test]
    fn judge_v2_char_rule_uses_the_row_reading() {
        let forms = forms("char\t万\t萬\tㄨㄢˋ\n");
        let v2 = Judge::LenientForms(&table(""), &forms);
        // 讀音符合才換。
        let (result, _) = score_row(&row_with("万好", "ㄨㄢˋ ㄏㄠˇ"), &["萬好"], &v2);
        assert_eq!(result.top1, 1);
        // 讀音不符不換。
        let (result, _) = score_row(&row_with("万好", "ㄇㄢˋ ㄏㄠˇ"), &["萬好"], &v2);
        assert_eq!(result.top1, 0);
    }

    #[test]
    fn accept_counts_any_listed_answer() {
        let lenient = table("");
        let judge = Judge::Lenient(&lenient);
        let mut row = row("慢慢的走過來");
        row.accept = vec!["慢慢地走過來".to_string()];
        // 候選等於可接受答案、不等於正解：算對，且記在 accept 欄位。
        let (result, _) = score_row(&row, &["慢慢地走過來"], &judge);
        assert_eq!(result.top1, 1);
        assert_eq!(result.accept_rows, 1);
        assert_eq!(result.accept_top1, 1);
        // 沒有可接受答案時同一候選算錯。
        let plain = row_with("慢慢的走過來", "ㄊㄚ");
        let (result, _) = score_row(&plain, &["慢慢地走過來"], &judge);
        assert_eq!(result.top1, 0);
        assert_eq!(result.accept_rows, 0);
        assert_eq!(result.accept_top1, 0);
    }

    #[test]
    fn accept_answer_is_normalized_by_the_judge() {
        // L3：候選與可接受答案各差一個 L1 的字也算對。
        let lenient = table("");
        let judge = Judge::Lenient(&lenient);
        let mut row = row("她很好");
        row.accept = vec!["妳很好".to_string()];
        let (result, _) = score_row(&row, &["你很好"], &judge);
        assert_eq!(result.top1, 1, "候選經 L1 後等於可接受答案");
        assert_eq!(result.accept_top1, 1);
        assert_eq!(result.accept_rows, 1);
    }

    fn accept_row(id: &str, sentence: &str) -> ht_eval::BopomolaRow {
        ht_eval::BopomolaRow {
            id: id.to_string(),
            context: String::new(),
            sentence: sentence.to_string(),
            reading: Some("ㄊㄚ".to_string()),
            accept: Vec::new(),
        }
    }

    fn accept_entry(row: usize, sha: &str, sentence: &str) -> ht_eval::AcceptEntry {
        ht_eval::AcceptEntry {
            row,
            sha256: sha.to_string(),
            sentence: sentence.to_string(),
            basis: "依據".to_string(),
        }
    }

    #[test]
    fn accept_file_must_match_the_loaded_rows() {
        let rows = vec![accept_row("t/1", "甲"), accept_row("t/2", "乙")];
        let lines = vec!["|甲|ㄊㄚ".to_string(), "|乙|ㄊㄚ".to_string()];
        let sha = ht_eval::sha256_hex(lines[1].as_bytes());
        let set = AcceptSet {
            set: "t",
            path: PathBuf::from("accept/t.tsv"),
            entries: vec![accept_entry(2, &sha, "乙乙")],
        };
        let by_id = accept_for_set(&set, &rows, Some(&lines)).unwrap();
        assert_eq!(by_id.get("t/2"), Some(&vec!["乙乙".to_string()]));

        // 列號不存在。
        let bad = AcceptSet {
            set: "t",
            path: PathBuf::from("accept/t.tsv"),
            entries: vec![accept_entry(3, &sha, "乙乙")],
        };
        let err = accept_for_set(&bad, &rows, Some(&lines)).unwrap_err();
        assert!(err.to_string().contains("第 3 列"), "{err}");

        // 列 SHA-256 不符（題庫改過）。
        let bad = AcceptSet {
            set: "t",
            path: PathBuf::from("accept/t.tsv"),
            entries: vec![accept_entry(1, &sha, "甲甲")],
        };
        let err = accept_for_set(&bad, &rows, Some(&lines)).unwrap_err();
        assert!(err.to_string().contains("SHA-256"), "{err}");

        // 沒有原文（learn 格式）不能套可接受答案。
        let err = accept_for_set(&set, &rows, None).unwrap_err();
        assert!(err.to_string().contains("管線格式"), "{err}");
    }

    #[test]
    fn accept_dir_maps_files_to_sets_and_skips_doubt() {
        let dir = temp_dir("accept-dir");
        let sha = "a".repeat(64);
        std::fs::write(
            dir.join("user-typing.tsv"),
            format!("1\t{sha}\t句子\t依據\n"),
        )
        .unwrap();
        // 不對應任何集合的檔（dev302）忽略。
        std::fs::write(dir.join("dev302.tsv"), format!("1\t{sha}\t句子\t依據\n")).unwrap();
        // doubt 檔是另一個格式，略過。
        std::fs::write(dir.join("user-typing.doubt.tsv"), "1\t").unwrap();
        let sets = load_accept_sets(&dir).unwrap();
        assert_eq!(sets.len(), 1, "只有 user-typing 對得上集合");
        assert_eq!(sets[0].set, "dev/user-typing");
        assert_eq!(sets[0].entries.len(), 1);
        // 目錄不存在是錯誤。
        assert!(load_accept_sets(&dir.join("nope")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn json_accept_fields_appear_only_with_accept() {
        let result = SetResult {
            name: "t".to_string(),
            n: 1,
            top1: 1,
            accept_rows: 1,
            accept_top1: 1,
            ..SetResult::default()
        };
        let meta = ReportMeta {
            top: 32,
            source: "src",
            judge: "判準乙",
            judge_version: JudgeVersion::V2,
            exact: false,
            accept: None,
            split: Split::All,
            latency: None,
        };
        let mut plain = Vec::new();
        write_json(std::slice::from_ref(&result), &meta, &mut plain).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&plain).unwrap();
        assert!(value.get("accept").is_none(), "沒給 --accept 不應多欄位");
        assert_eq!(value["judge_version"], "v2");
        assert!(value["sets"][0].get("accepted").is_none());

        let meta = ReportMeta {
            accept: Some((1, 1)),
            judge_version: JudgeVersion::V1,
            ..meta
        };
        let mut with_accept = Vec::new();
        write_json(std::slice::from_ref(&result), &meta, &mut with_accept).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&with_accept).unwrap();
        assert_eq!(value["accept"]["entries"], 1);
        assert_eq!(value["accept"]["rows"], 1);
        assert_eq!(value["accept"]["top1"], 1);
        assert_eq!(value["sets"][0]["accepted"]["top1"], 1);
        assert_eq!(value["sets"][0]["accepted"]["rows"], 1);
        assert!(value.get("judge_version").is_none(), "v1 不應多欄位");
    }

    #[test]
    fn judge_version_parse_is_case_sensitive() {
        assert_eq!(JudgeVersion::parse("v1"), Some(JudgeVersion::V1));
        assert_eq!(JudgeVersion::parse("v2"), Some(JudgeVersion::V2));
        assert_eq!(JudgeVersion::parse("V2"), None);
        assert_eq!(JudgeVersion::parse(""), None);
        assert_eq!(JudgeVersion::V1.as_str(), "v1");
        assert_eq!(JudgeVersion::V2.as_str(), "v2");
    }
}
