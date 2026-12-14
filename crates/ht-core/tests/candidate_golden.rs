//! zh 候選組裝的 golden 快照。
//!
//! Phase 4 要把注音候選組裝搬進引擎；搬完之後就沒有舊路徑可以對照，所以先把
//! **現在**疊在同一份資料根上的行為凍結下來：
//!
//! * 每個案例的輸入按鍵序列；
//! * 每一鍵之後的 preedit 與游標，以及這一鍵直接送出的文字（`Enter`、選單）；
//! * 最後的完整候選清單（照順序，每筆 `surface` 與 `cost`）；
//! * 每個候選索引選了之後的 preedit、立即送出的文字，以及再 `commit()` 之後
//!   的送出文字、preedit 與累計左文。
//!
//! 這支測試只讀 `surface`／`cost`，不碰 `span`／`start`／`language`。
//!
//! 第 2 版（[`GOLDEN_VERSION`]）每個案例多了 `oracle`：有目標句的案例（bopomola
//! 前 20 題）記「目標句在候選前 10 名／前 32 名」與名次；沒有目標句的案例是
//! `null`。oracle 另外用深度 32 的 session 算，不影響快照記錄的候選（10 個）與
//! 選字。舊版 fixture 沒有這個欄位，直接重 bless、不向後相容。
//!
//! 產生與比對：
//!
//! ```text
//! HT_BLESS=1 cargo nextest run -p ht-core --test candidate_golden   # 重新產生
//! cargo nextest run -p ht-core --test candidate_golden              # 比對
//! ```
//!
//! 資料（`build-zh`、`build-zh-bigram`、`english`、日文 pack）不存在時整支測試
//! 跳過，照既有 ht-core 測試的 pattern 走 `ht_testdata::report_missing`：
//! 本機未設 `HT_REQUIRE_DATA` 時印 `SKIP：` 跳過（`test-windows` 無資料包
//! 就靠這個語意），CI 設 `HT_REQUIRE_DATA=1` 時缺資料直接 panic。
//!
//! bopomola 那 20 題的輸入按鍵有兩條來源，兩條都不需要把產生的讀音檔放進
//! 版控（`generated/*.readings` 是小麥注音詞庫的衍生工作，見 `.gitignore`）：
//!
//! 1. 讀音檔存在時照舊用它：先找 repo 內的
//!    `testdata/eval/bopomola/generated/daily.readings`（本機若產生在 repo 內），
//!    再退回 repo 上一層共用根（由 git 共同目錄推出）的同名本機快取。
//! 2. 兩者都沒有（CI 就是這樣：資料包不含 `eval/`）時，改用 fixture 已記錄的
//!    按鍵序列當輸入，目標句從 tracked 的 `testdata/eval/bopomola/sets/daily.txt`
//!    依同序取得。fixture 的 `keys` 本來就是讀音檔推導出來的按鍵，所以 CI
//!    一樣比滿 31 案，只差那 20 題的輸入由 fixture 自己提供（輸出、候選、
//!    oracle 仍逐欄比對）。
//!
//! 所以 `HT_REQUIRE_DATA=1` 時一定要比滿 31 案；不再因為缺讀音檔靜默只比
//! 11 案。`HT_CANDIDATE_GOLDEN_NO_READINGS=1` 會強制走第 2 條來源，用來在
//! 有讀音檔的機器上驗 CI 那條路徑。
//!
//! 這個 fixture 凍結的是 ht-core 的統計路徑：沒有載入 zh-select 模型、沒有日文
//! 神經重排，所以同一份資料根、同一份程式重跑會逐位元相同。`max_candidates`
//! 設 10，剛好是一個直欄的選字量，每個記錄下來的索引都能重播選字。

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use ht_core::ja::decode::JaDecoder;
use ht_core::key::Key;
use ht_core::mixed::English;
use ht_core::score::ScoreContext;
use ht_core::session::{Session, SessionConfig};
use ht_core::zh::keyboard::Keyboard;
use ht_core::zh::syllable::parse_reading;
use ht_core::{KeyCode, Mode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod support;

/// fixture 格式版號；欄位形狀改變時遞增（第 2 版加 `oracle`）。
const GOLDEN_VERSION: u32 = 2;

/// oracle 的候選深度：目標句是否在前 32 名。
const ORACLE_DEPTH: usize = 32;

/// oracle 的前 10 名門檻（TSF 候選窗一頁）。
const ORACLE_TOP10: usize = 10;

/// 候選數上限；等於一個直欄的選字量，讓每個索引都能重播比對。
const MAX_CANDIDATES: usize = 10;

/// bopomola 讀音檔在評測集根目錄下的相對路徑（產生的本機快取，不進版控）。
const READINGS_REL: &str = "eval/bopomola/generated/daily.readings";

/// tracked 的 bopomola 日常集（CC0）：`前文|句子`，與讀音檔同序。
const DAILY_SET_REL: &str = "eval/bopomola/sets/daily.txt";

/// 讀音檔的候選位置，依序是 repo 內、repo 上一層共用根；前 20 題收進
/// fixture。純函式，方便測順序。
fn readings_candidates(repo: &Path, shared: Option<&Path>) -> Vec<PathBuf> {
    let mut out = vec![repo.join(READINGS_REL)];
    if let Some(shared) = shared {
        out.push(shared.join(READINGS_REL));
    }
    out
}

/// 讀 bopomola 讀音檔：repo 內優先，其次共用根的本機快取；兩者都沒有回 `None`。
fn readings_text_from(repo: &Path, shared: Option<&Path>) -> Option<String> {
    readings_candidates(repo, shared)
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
}

/// 本機實際可用的讀音檔內容（`None`＝repo 與共用根都沒有，例如 CI）。
fn readings_text() -> Option<String> {
    readings_text_from(&ht_testdata::repo_testdata(), ht_testdata::shared_root())
}

/// 負控制：`HT_CANDIDATE_GOLDEN_NO_READINGS=1` 強制走 fixture 按鍵，
/// 用來在有讀音檔的機器上驗 CI 那條路徑。
fn forced_fixture_keys() -> bool {
    std::env::var_os("HT_CANDIDATE_GOLDEN_NO_READINGS").is_some()
}

/// tracked 的 `sets/daily.txt` 前 [`BOPOMOLA_LIMIT`] 句目標句（與讀音檔同序）。
///
/// 讀音檔缺席時用它補目標句；檔案本身進版控（CC0），不依賴資料根。
fn daily_sentences() -> Vec<String> {
    let path = ht_testdata::repo_testdata().join(DAILY_SET_REL);
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "讀 {} 失敗：{err}；這是 repo 內 tracked 的 CC0 集，不該缺",
            path.display()
        )
    });
    raw.lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .filter_map(|line| line.split('|').nth(1))
        .map(str::trim)
        .filter(|sentence| !sentence.is_empty())
        .take(BOPOMOLA_LIMIT)
        .map(str::to_string)
        .collect()
}

/// 收進 fixture 的 bopomola 題數。
const BOPOMOLA_LIMIT: usize = 20;

/// fixture 案例總數：11 個固定語料＋bopomola 前 20 題。CI
/// （`HT_REQUIRE_DATA=1`）必須比滿這個數。
const EXPECTED_CASES: usize = 31;

// ---------------------------------------------------------------------------
// fixture 結構
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Golden {
    version: u32,
    /// 產生這份 fixture 的 session 設定；設定一變，比對就會指出來。
    config: FixtureConfig,
    cases: Vec<Case>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct FixtureConfig {
    mode: String,
    max_candidates: usize,
    zh_lexicon: String,
    zh_bigram: String,
    english: String,
    ja_pack: String,
    ja_particle_rewrite: bool,
    ja_live: bool,
    ja_neural: bool,
    zh_select_model: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Case {
    id: String,
    /// 逐鍵輸入；特殊鍵寫成 `<space>`、`<left>`、`<enter>`。
    keys: Vec<String>,
    /// 每一鍵之後的狀態（已套用這一鍵直接送出的文字）。
    steps: Vec<Step>,
    /// 整串輸入後累計送出的左文。
    left: String,
    /// 最後的完整候選清單，照 session 給的順序。
    candidates: Vec<CandidateRec>,
    /// 每個候選索引選了之後的結果。
    picks: Vec<Pick>,
    /// 目標句在候選前 N 名的資訊；沒有目標句的案例是 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oracle: Option<Oracle>,
}

/// 目標句在候選清單的前 N 名資訊。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Oracle {
    /// 目標句的排名（1 起算）；`None`＝不在前 32 名。
    rank: Option<usize>,
    /// 目標句是否在前 10 名。
    in_top10: bool,
    /// 目標句是否在前 32 名。
    in_top32: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Step {
    preedit: String,
    cursor_utf16: usize,
    cursor_rune: usize,
    /// 這一鍵直接送出的文字；沒有直接送出時是空字串。
    committed: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct CandidateRec {
    surface: String,
    cost: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Pick {
    index: usize,
    /// 選字後的 preedit。
    selected: String,
    /// 選字本身立即送出的文字（選單、整段英文）；沒有時是空字串。
    immediate: String,
    /// 立即送出之後的 preedit（沒有立即送出時與 `selected` 相同）。
    after_select: String,
    /// 再呼叫 `commit()` 送出的文字。
    commit_text: String,
    /// `commit()` 之後的 preedit。
    after_commit: String,
    /// `commit()` 之後的累計左文。
    left: String,
}

// ---------------------------------------------------------------------------
// 輸入按鍵
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    Ch(char),
    Space,
    Left,
    Enter,
}

impl Tok {
    fn label(self) -> String {
        match self {
            Tok::Ch(ch) => ch.to_string(),
            Tok::Space => "<space>".to_string(),
            Tok::Left => "<left>".to_string(),
            Tok::Enter => "<enter>".to_string(),
        }
    }

    fn key(self) -> Key {
        match self {
            Tok::Ch(ch) => Key::char(ch, false),
            Tok::Space => Key::new(KeyCode::Space, None, false),
            Tok::Left => Key::new(KeyCode::ArrowLeft, None, false),
            Tok::Enter => Key::new(KeyCode::Enter, None, false),
        }
    }

    /// [`Tok::label`] 的反向：把 fixture 記的按鍵標籤還原成 token。
    fn parse(label: &str) -> Option<Tok> {
        match label {
            "<space>" => Some(Tok::Space),
            "<left>" => Some(Tok::Left),
            "<enter>" => Some(Tok::Enter),
            _ => {
                let mut chars = label.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) => Some(Tok::Ch(ch)),
                    _ => None,
                }
            }
        }
    }
}

fn chars(text: &str) -> Vec<Tok> {
    text.chars().map(Tok::Ch).collect()
}

/// 一個要凍結的案例：識別碼、按鍵，以及（有的話）目標句。
struct CaseSpec {
    id: String,
    tokens: Vec<Tok>,
    /// bopomola 題目的正解；oracle 用它算目標句在不在候選前 N 名。
    goal: Option<String>,
}

impl CaseSpec {
    fn new(id: String, tokens: Vec<Tok>) -> Self {
        Self {
            id,
            tokens,
            goal: None,
        }
    }
}

/// 11 個固定語料案例。
fn core_cases() -> Vec<(String, Vec<Tok>)> {
    let mut semicolon = chars(";528");
    semicolon.push(Tok::Space);
    let mut left = chars("ji3su3");
    left.push(Tok::Left);
    let mut wo_hello = chars("ji3");
    wo_hello.push(Tok::Enter);
    wo_hello.extend(chars("hello"));
    let mut watashi_enter = chars("watashi");
    watashi_enter.push(Tok::Enter);
    watashi_enter.extend(chars("su3"));
    vec![
        ("ji3su3".to_string(), chars("ji3su3")),
        ("su3".to_string(), chars("su3")),
        ("semicolon-528-space".to_string(), semicolon),
        ("ji3su3-left".to_string(), left),
        ("n-unfinished".to_string(), chars("n")),
        ("hello".to_string(), chars("hello")),
        ("hello-su3".to_string(), chars("hellosu3")),
        ("wo-hello".to_string(), wo_hello),
        ("watashi".to_string(), chars("watashi")),
        ("washi".to_string(), chars("washi")),
        ("watashi-enter-su3".to_string(), watashi_enter),
    ]
}

/// 全部案例：11 個固定語料（沒有目標句）＋bopomola 前 20 題（有目標句）。
fn all_cases() -> Vec<CaseSpec> {
    let mut cases: Vec<CaseSpec> = core_cases()
        .into_iter()
        .map(|(id, tokens)| CaseSpec::new(id, tokens))
        .collect();
    cases.extend(bopomola_cases());
    cases
}

/// 讀 bopomola 前 20 題的讀音，轉成鍵盤按鍵。
///
/// 讀音檔（repo 內或共用根）存在時用它推導按鍵；兩者都沒有時退回 fixture
/// 已記錄的按鍵，所以 CI 一樣有 20 題。
fn bopomola_cases() -> Vec<CaseSpec> {
    if !forced_fixture_keys() {
        if let Some(raw) = readings_text() {
            return bopomola_cases_from_readings(&raw);
        }
        eprintln!(
            "candidate_golden：找不到 bopomola 讀音檔（repo 與共用根都沒有），改用 fixture 記錄的按鍵序列，目標句取自 {}",
            ht_testdata::repo_testdata().join(DAILY_SET_REL).display()
        );
    }
    bopomola_cases_from_fixture()
}

/// 用讀音檔推導前 20 題的按鍵；讀音轉不成按鍵的題目跳過並註記。
fn bopomola_cases_from_readings(raw: &str) -> Vec<CaseSpec> {
    let keyboard = Keyboard::standard();
    let mut out = Vec::new();
    for (index, line) in raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(BOPOMOLA_LIMIT)
        .enumerate()
    {
        let mut fields = line.split('|');
        let _empty = fields.next();
        let surface = fields.next().unwrap_or("");
        let reading = fields.next().unwrap_or("");
        let mut tokens = Vec::new();
        let mut mapped = true;
        for syllable in parse_reading(reading) {
            match keyboard.keys(&syllable) {
                Ok(keys) => tokens.extend(keys.chars().map(Tok::Ch)),
                Err(err) => {
                    eprintln!("SKIP：bopomola 第 {index} 題（{surface}）音節 {syllable} 無法轉成按鍵：{err}");
                    mapped = false;
                    break;
                }
            }
        }
        if mapped {
            out.push(CaseSpec {
                id: format!("bopomola-{index:02}"),
                tokens,
                goal: Some(surface.to_string()),
            });
        }
    }
    out
}

/// 讀音檔缺席時（CI）用 fixture 已記錄的按鍵序列當輸入。
///
/// fixture 的 `keys` 就是當初用讀音檔推導出來的按鍵，逐字相同；目標句從
/// tracked 的 `sets/daily.txt` 依同序取得（與 `daily.readings` 同序），所以
/// 不必把產生的讀音檔放進版控也能比滿 31 案。只有那 20 題的輸入來自
/// fixture，輸出（候選、選字、oracle）仍逐欄比對。
fn bopomola_cases_from_fixture() -> Vec<CaseSpec> {
    let golden = load_fixture();
    let goals = daily_sentences();
    let recorded = golden
        .cases
        .iter()
        .filter(|case| case.id.starts_with("bopomola-"))
        .collect::<Vec<_>>();
    assert_eq!(
        recorded.len(),
        BOPOMOLA_LIMIT,
        "fixture 應有 {BOPOMOLA_LIMIT} 個 bopomola 案例；用 HT_BLESS=1 重新產生"
    );
    assert_eq!(
        goals.len(),
        BOPOMOLA_LIMIT,
        "{} 應至少有 {BOPOMOLA_LIMIT} 句（與 daily.readings 同序）",
        ht_testdata::repo_testdata().join(DAILY_SET_REL).display()
    );
    recorded
        .into_iter()
        .zip(goals)
        .map(|(case, goal)| CaseSpec {
            id: case.id.clone(),
            tokens: case
                .keys
                .iter()
                .map(|label| {
                    Tok::parse(label)
                        .unwrap_or_else(|| panic!("{}：無法解析 fixture 的按鍵 {label:?}", case.id))
                })
                .collect(),
            goal: Some(goal),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// session
// ---------------------------------------------------------------------------

struct Context {
    zh: &'static support::ZhFixture,
    ja: Arc<JaDecoder>,
    english: Arc<English>,
}

fn context() -> Option<Context> {
    let Some(zh) = support::zh_fixture() else {
        ht_testdata::report_missing("缺少 build-zh 或 build-zh-bigram 注音資料包");
        return None;
    };
    let Some(decoder) = support::ja_decoder_copy() else {
        ht_testdata::report_missing(&format!("缺少測試資料：{}", support::JA_PACK));
        return None;
    };
    let Some(english_dir) = ht_testdata::path(ht_core::mixed::ENGLISH_PACK_SUBDIR) else {
        ht_testdata::report_missing("缺少 english/ 英文資料包");
        return None;
    };
    Some(Context {
        zh,
        ja: Arc::new(decoder.with_particle_rewrite(true)),
        english: english(&english_dir),
    })
}

/// 共用英文詞表；整個 test binary 只載入一次。
fn english(dir: &Path) -> Arc<English> {
    static CACHE: OnceLock<Arc<English>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            English::load_from(dir)
                .map(Arc::new)
                .unwrap_or_else(|err| panic!("english/ 資料包載入失敗：{err}"))
        })
        .clone()
}

fn new_session(ctx: &Context) -> Session {
    new_session_with(ctx, MAX_CANDIDATES)
}

/// 建 session；`max_candidates` 決定候選深度（oracle 用 32，快照用 10）。
fn new_session_with(ctx: &Context, max_candidates: usize) -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.max_candidates = max_candidates;
    config.zh_lexicon = Some(Arc::clone(&ctx.zh.lexicon));
    config.zh_ctx = Some(ScoreContext {
        unknown_cost: 30_000,
        ..ScoreContext::default()
    });
    config.zh_lm = Some(Arc::clone(&ctx.zh.lm));
    config.english = Some(Arc::clone(&ctx.english));
    config.ja = Some(Arc::clone(&ctx.ja));
    // 逐字変換開著、deferred sentence 預覽同步輸出；時間參數不影響 preedit。
    config.ja_live.enabled = true;
    Session::new(config)
}

fn fixture_config() -> FixtureConfig {
    FixtureConfig {
        mode: "mixed".to_string(),
        max_candidates: MAX_CANDIDATES,
        zh_lexicon: "build-zh".to_string(),
        zh_bigram: "build-zh-bigram".to_string(),
        english: "english".to_string(),
        ja_pack: support::JA_PACK.to_string(),
        ja_particle_rewrite: true,
        ja_live: true,
        ja_neural: false,
        zh_select_model: false,
    }
}

// ---------------------------------------------------------------------------
// 產生
// ---------------------------------------------------------------------------

/// 逐鍵重播；回傳每一鍵之後的狀態。
///
/// 直接送出的文字比照引擎的 `apply_key`：`Enter` 在沒有組字時送出，其他鍵在
/// 待提交區且組合已結束（或只送出局部 range）時立刻送走。
fn replay(session: &mut Session, tokens: &[Tok]) -> Vec<Step> {
    let mut steps = Vec::with_capacity(tokens.len());
    for token in tokens {
        let key = token.key();
        let enters = key.code == KeyCode::Enter;
        let snapshot = session.press(key);
        let mut committed = String::new();
        if enters {
            if !snapshot.composing() {
                committed = session.commit();
            }
        } else if session.has_pending_commit()
            && (!snapshot.composing() || session.pending_commit_keeps_composition())
        {
            committed = session.commit();
        }
        let snapshot = session.snapshot();
        steps.push(Step {
            preedit: snapshot.preedit,
            cursor_utf16: snapshot.cursor_utf16,
            cursor_rune: snapshot.cursor_rune,
            committed,
        });
    }
    steps
}

fn generate_case(ctx: &Context, spec: &CaseSpec) -> Case {
    let id = spec.id.as_str();
    let tokens = spec.tokens.as_slice();
    let keys = tokens.iter().map(|token| token.label()).collect::<Vec<_>>();
    let mut session = new_session(ctx);
    let steps = replay(&mut session, tokens);
    let left = session.committed().to_string();
    let candidates = session
        .candidates()
        .iter()
        .map(|candidate| CandidateRec {
            surface: candidate.surface.clone(),
            cost: candidate.cost,
        })
        .collect::<Vec<_>>();

    let picks = (0..candidates.len())
        .map(|index| {
            let mut session = new_session(ctx);
            let _ = replay(&mut session, tokens);
            let selected = session
                .choose_candidate(index)
                .unwrap_or_else(|| panic!("{id}：候選 {index} 應該能套用"))
                .preedit;
            let immediate = if session.has_pending_commit() {
                session.commit()
            } else {
                String::new()
            };
            let after_select = session.preedit();
            let commit_text = session.commit();
            let after_commit = session.preedit();
            let left = session.committed().to_string();
            Pick {
                index,
                selected,
                immediate,
                after_select,
                commit_text,
                after_commit,
                left,
            }
        })
        .collect();

    let oracle = spec.goal.as_deref().map(|goal| {
        let mut session = new_session_with(ctx, ORACLE_DEPTH);
        let _ = replay(&mut session, tokens);
        oracle_from_candidates(
            session
                .candidates()
                .iter()
                .map(|candidate| candidate.surface.as_str()),
            goal,
        )
    });

    Case {
        id: id.to_string(),
        keys,
        steps,
        left,
        candidates,
        picks,
        oracle,
    }
}

/// 目標句在候選前 N 名的資訊；純函式，方便測「改名後 oracle 變 false」。
fn oracle_from_candidates<'a>(candidates: impl Iterator<Item = &'a str>, goal: &str) -> Oracle {
    let rank = candidates
        .enumerate()
        .find(|(_, surface)| *surface == goal)
        .map(|(index, _)| index + 1)
        .filter(|rank| *rank <= ORACLE_DEPTH);
    Oracle {
        rank,
        in_top10: rank.is_some_and(|rank| rank <= ORACLE_TOP10),
        in_top32: rank.is_some(),
    }
}

fn generate(ctx: &Context, cases: &[CaseSpec]) -> Golden {
    Golden {
        version: GOLDEN_VERSION,
        config: fixture_config(),
        cases: cases.iter().map(|spec| generate_case(ctx, spec)).collect(),
    }
}

// ---------------------------------------------------------------------------
// fixture 存取與比對
// ---------------------------------------------------------------------------

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("candidate_golden.json")
}

fn blessed() -> bool {
    std::env::var_os("HT_BLESS").is_some()
}

fn write_fixture(golden: &Golden) {
    let path = fixture_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("建立 fixtures 目錄");
    }
    let mut json = serde_json::to_string_pretty(golden).expect("序列化 candidate golden");
    json.push('\n');
    std::fs::write(&path, json).expect("寫入 candidate golden");
    let keys: usize = golden.cases.iter().map(|case| case.keys.len()).sum();
    let candidates: usize = golden.cases.iter().map(|case| case.candidates.len()).sum();
    let picks: usize = golden.cases.iter().map(|case| case.picks.len()).sum();
    let top10 = golden
        .cases
        .iter()
        .filter(|case| case.oracle.as_ref().is_some_and(|oracle| oracle.in_top10))
        .count();
    let top32 = golden
        .cases
        .iter()
        .filter(|case| case.oracle.as_ref().is_some_and(|oracle| oracle.in_top32))
        .count();
    eprintln!(
        "已更新 candidate golden：{}（{} 個案例、{keys} 個按鍵、{candidates} 個候選、{picks} 次選字；目標句在 top10 {} 案、top32 {} 案）",
        path.display(),
        golden.cases.len(),
        top10,
        top32
    );
}

fn load_fixture() -> &'static Golden {
    static CACHE: OnceLock<Golden> = OnceLock::new();
    CACHE.get_or_init(|| {
        let path = fixture_path();
        let raw = std::fs::read_to_string(&path).unwrap_or_else(|err| {
            panic!(
                "讀 candidate golden {} 失敗：{err}；用 HT_BLESS=1 重新產生",
                path.display()
            )
        });
        serde_json::from_str(&raw).expect("解析 candidate golden")
    })
}

/// 找第一個不同的位置；回傳人類可讀的路徑與兩邊的值。
fn first_difference(path: &str, want: &Value, got: &Value) -> Option<String> {
    match (want, got) {
        (Value::Object(want_map), Value::Object(got_map)) => {
            for (key, want_value) in want_map {
                let Some(got_value) = got_map.get(key) else {
                    return Some(format!("{path}.{key}：fixture 有，實際沒有"));
                };
                if let Some(diff) =
                    first_difference(&format!("{path}.{key}"), want_value, got_value)
                {
                    return Some(diff);
                }
            }
            for key in got_map.keys() {
                if !want_map.contains_key(key) {
                    return Some(format!("{path}.{key}：實際有，fixture 沒有"));
                }
            }
            None
        }
        (Value::Array(want_items), Value::Array(got_items)) => {
            if want_items.len() != got_items.len() {
                return Some(format!(
                    "{path}：長度 fixture {} ≠ 實際 {}（順序或數量改變）",
                    want_items.len(),
                    got_items.len()
                ));
            }
            for (index, (want_item, got_item)) in want_items.iter().zip(got_items).enumerate() {
                if let Some(diff) =
                    first_difference(&format!("{path}[{index}]"), want_item, got_item)
                {
                    return Some(diff);
                }
            }
            None
        }
        _ => (want != got).then(|| format!("{path}：fixture {want} ≠ 實際 {got}")),
    }
}

/// 比對單一案例，不一致時指出第一個不同的欄位。
fn compare_case(want: &Case, got: &Case) {
    let want_value = serde_json::to_value(want).expect("序列化 fixture 案例");
    let got_value = serde_json::to_value(got).expect("序列化實際案例");
    if let Some(diff) = first_difference(&format!("cases[{}]", got.id), &want_value, &got_value) {
        panic!(
            "候選 golden 不一致：\n{diff}\n\n若這是刻意的行為變更，用 HT_BLESS=1 重新產生 fixture。"
        );
    }
}

/// 依 fixture 的順序逐案產生、比對。
///
/// bopomola 那 20 題的輸入一定會湊齊（讀音檔或 fixture 記錄的按鍵），所以
/// `HT_REQUIRE_DATA=1` 時固定比滿 [`EXPECTED_CASES`] 案。逐案比對讓不一致在
/// 第一個案例就 Fail，不必先跑完整份。
fn run_compare() {
    if blessed() {
        return;
    }
    let Some(ctx) = context() else {
        return;
    };
    let golden = load_fixture();
    assert_eq!(
        golden.version, GOLDEN_VERSION,
        "candidate golden 版號不符，請用 HT_BLESS=1 重新產生"
    );
    assert_eq!(
        golden.config,
        fixture_config(),
        "session 設定與 fixture 不同；確認刻意的話用 HT_BLESS=1 重新產生"
    );

    assert_eq!(
        golden.cases.len(),
        EXPECTED_CASES,
        "candidate golden fixture 應有 {EXPECTED_CASES} 案；用 HT_BLESS=1 重新產生"
    );
    let cases = all_cases();
    let mut compared = 0usize;
    let actual_ids: std::collections::HashSet<&str> =
        cases.iter().map(|spec| spec.id.as_str()).collect();
    let mut want_iter = golden.cases.iter();
    for spec in &cases {
        let id = spec.id.as_str();
        let want = loop {
            let Some(want) = want_iter.next() else {
                panic!("fixture 缺少案例 {id}；用 HT_BLESS=1 重新產生");
            };
            if want.id == *id {
                break want;
            }
            if want.id.starts_with("bopomola-") && !actual_ids.contains(want.id.as_str()) {
                eprintln!(
                    "SKIP：fixture 的 {} 這次沒有對應輸入（fixture 與後備按鍵不一致），略過比對",
                    want.id
                );
                continue;
            }
            panic!(
                "fixture 案例順序不符：預期 {}，實際 {id}；用 HT_BLESS=1 重新產生",
                want.id
            );
        };
        compare_case(want, &generate_case(&ctx, spec));
        compared += 1;
    }
    for want in want_iter {
        if want.id.starts_with("bopomola-") && !actual_ids.contains(want.id.as_str()) {
            eprintln!(
                "SKIP：fixture 的 {} 這次沒有對應輸入（fixture 與後備按鍵不一致），略過比對",
                want.id
            );
            continue;
        }
        panic!("fixture 缺少案例 {}；用 HT_BLESS=1 重新產生", want.id);
    }
    if ht_testdata::require_data() {
        assert_eq!(
            compared, EXPECTED_CASES,
            "HT_REQUIRE_DATA=1（CI）必須比滿 {EXPECTED_CASES} 案，實際只比了 {compared} 案"
        );
    } else if compared != EXPECTED_CASES {
        eprintln!(
            "SKIP：candidate golden 只比了 {compared}/{EXPECTED_CASES} 案（bopomola 那 20 題的輸入沒湊齊）；CI 設 HT_REQUIRE_DATA=1 會直接失敗"
        );
    }
    eprintln!("candidate_golden：比對 {compared}/{EXPECTED_CASES} 案");
}

// ---------------------------------------------------------------------------
// 測試
// ---------------------------------------------------------------------------

/// `HT_BLESS=1` 時重新產生整份 fixture；平常跳過。
#[test]
fn test_bless_writes_fixture() {
    if !blessed() {
        return;
    }
    let Some(ctx) = context() else {
        return;
    };
    // bless 一定要用讀音檔推導按鍵；拿 fixture 自己的按鍵重生 fixture 是循環。
    assert!(
        readings_text().is_some() && !forced_fixture_keys(),
        "HT_BLESS=1 需要 bopomola 讀音檔（{}）且不能設 HT_CANDIDATE_GOLDEN_NO_READINGS",
        ht_testdata::repo_testdata().join(READINGS_REL).display()
    );
    let cases = all_cases();
    assert_eq!(
        cases.len(),
        EXPECTED_CASES,
        "bless 前必須湊滿 {EXPECTED_CASES} 案（缺 bopomola 讀音時不要寫出殘缺 fixture）"
    );
    let golden = generate(&ctx, &cases);
    write_fixture(&golden);
}

/// 把目標句的那個候選改名：oracle 變 false，快照其餘欄位不動。
#[test]
fn renaming_the_goal_candidate_flips_only_oracle() {
    let candidates = ["別的", "目標句", "第三"]
        .iter()
        .map(|surface| CandidateRec {
            surface: (*surface).to_string(),
            cost: 0,
        })
        .collect::<Vec<_>>();
    let oracle = oracle_from_candidates(
        candidates
            .iter()
            .map(|candidate| candidate.surface.as_str()),
        "目標句",
    );
    assert_eq!(oracle.rank, Some(2));
    assert!(oracle.in_top10 && oracle.in_top32);
    let case = Case {
        id: "oracle-test".to_string(),
        keys: Vec::new(),
        steps: Vec::new(),
        left: String::new(),
        candidates,
        picks: Vec::new(),
        oracle: Some(oracle),
    };
    let before = serde_json::to_value(&case).unwrap();

    let mut renamed = case.clone();
    renamed.candidates[1].surface = "被改名".to_string();
    renamed.oracle = Some(oracle_from_candidates(
        renamed
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str()),
        "目標句",
    ));
    let after = serde_json::to_value(&renamed).unwrap();
    let flipped = renamed.oracle.as_ref().unwrap();
    assert_eq!(flipped.rank, None, "改名後目標句不再出現");
    assert!(!flipped.in_top10 && !flipped.in_top32);

    // 除了被改名的候選與 oracle，其餘快照完全相同。
    let mut before_map = before.as_object().unwrap().clone();
    let mut after_map = after.as_object().unwrap().clone();
    before_map.remove("oracle");
    after_map.remove("oracle");
    let mut before_candidates = before_map["candidates"].as_array().unwrap().clone();
    let mut after_candidates = after_map["candidates"].as_array().unwrap().clone();
    before_candidates[1] = serde_json::json!({"surface": "<renamed>", "cost": 0});
    after_candidates[1] = serde_json::json!({"surface": "<renamed>", "cost": 0});
    before_map["candidates"] = serde_json::Value::Array(before_candidates);
    after_map["candidates"] = serde_json::Value::Array(after_candidates);
    assert_eq!(
        serde_json::Value::Object(before_map),
        serde_json::Value::Object(after_map),
        "改名只應動 oracle 與那個候選字串"
    );
}

/// fixture 裡記的 oracle 要跟候選清單一致（排名、兩個門檻）。
#[test]
fn fixture_oracle_rank_and_thresholds_agree() {
    let golden = load_fixture();
    let mut with_goal = 0;
    for case in &golden.cases {
        let Some(oracle) = &case.oracle else {
            continue;
        };
        with_goal += 1;
        assert!(
            oracle.in_top32 == oracle.rank.is_some(),
            "{}：in_top32 應由 rank 決定",
            case.id
        );
        match oracle.rank {
            Some(rank) => {
                assert!((1..=ORACLE_DEPTH).contains(&rank), "{}：{rank}", case.id);
                assert_eq!(
                    oracle.in_top10,
                    rank <= ORACLE_TOP10,
                    "{}：top10 應由 rank 決定",
                    case.id
                );
            }
            None => assert!(!oracle.in_top10, "{}：不在前 32 就不會在前 10", case.id),
        }
    }
    assert_eq!(with_goal, 20, "bopomola 前 20 題應帶目標句");
}

/// 固定語料與 bopomola 前 20 題的完整比對。
///
/// 所有案例放在同一個 test，讓 zh 詞典與日文 pack 在自己的行程只解碼一次；
/// 逐案例拆成多個 test 會讓 nextest 每個測試各開一個行程、各自重載約 1 GB
/// 的資料。
#[test]
fn test_candidate_golden_matches_fixture() {
    run_compare();
}

// ---------------------------------------------------------------------------
// bopomola 輸入來源（讀音檔或 fixture 按鍵）
// ---------------------------------------------------------------------------

/// per-process 唯一的暫存評測集根目錄（含 `eval/bopomola/generated/`）。
fn scratch_root(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("ht-candidate-golden-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("eval/bopomola/generated")).expect("建立暫存目錄");
    dir
}

/// 讀音檔的查找順序：repo 內優先，其次共用根，兩者都沒有才是 `None`。
#[test]
fn readings_lookup_prefers_repo_copy() {
    let repo = scratch_root("repo");
    let shared = scratch_root("shared");
    let repo_file = repo.join(READINGS_REL);
    let shared_file = shared.join(READINGS_REL);
    std::fs::write(&repo_file, "repo\n").expect("寫 repo 的讀音檔");
    std::fs::write(&shared_file, "shared\n").expect("寫共用根的讀音檔");

    assert_eq!(
        readings_text_from(&repo, Some(&shared)).as_deref(),
        Some("repo\n"),
        "repo 內有讀音檔時應先讀它，不是共用根"
    );
    std::fs::remove_file(&repo_file).expect("刪 repo 的讀音檔");
    assert_eq!(
        readings_text_from(&repo, Some(&shared)).as_deref(),
        Some("shared\n"),
        "repo 內沒有時退回共用根"
    );
    std::fs::remove_file(&shared_file).expect("刪共用根的讀音檔");
    assert_eq!(
        readings_text_from(&repo, Some(&shared)),
        None,
        "兩者都沒有時回 None（CI 就是走這條）"
    );
    assert_eq!(
        readings_text_from(&repo, None),
        None,
        "沒有共用根（不在 git 工作區）時也要能回 None"
    );

    for dir in [&repo, &shared] {
        std::fs::remove_dir_all(dir).expect("清掉暫存目錄");
    }
}

/// 讀音檔缺席時的後備輸入：fixture 的按鍵逐字可還原，目標句與 tracked 的
/// `sets/daily.txt` 同序。
#[test]
fn fixture_bopomola_cases_are_replayable() {
    let specs = bopomola_cases_from_fixture();
    assert_eq!(
        specs.len(),
        BOPOMOLA_LIMIT,
        "後備輸入應湊滿 {BOPOMOLA_LIMIT} 題"
    );
    let golden = load_fixture();
    let recorded = golden
        .cases
        .iter()
        .filter(|case| case.id.starts_with("bopomola-"))
        .collect::<Vec<_>>();
    let goals = daily_sentences();
    assert_eq!(goals.len(), BOPOMOLA_LIMIT, "daily.txt 應有 20 句以上");
    for ((spec, case), goal) in specs.iter().zip(&recorded).zip(&goals) {
        assert_eq!(spec.id, case.id);
        let labels = spec
            .tokens
            .iter()
            .map(|token| token.label())
            .collect::<Vec<_>>();
        assert_eq!(labels, case.keys, "{}：fixture 的按鍵要能逐字還原", spec.id);
        assert_eq!(
            spec.goal.as_deref(),
            Some(goal.as_str()),
            "{}：目標句取自 tracked 的 daily.txt",
            spec.id
        );
    }
}

/// 有讀音檔時，兩條路徑的輸入要完全相同（按鍵與目標句）；本機沒有讀音檔
/// 時印 `SKIP：` 略過，CI 只跑得到後備那條。
#[test]
fn fixture_fallback_matches_readings_inputs() {
    let Some(raw) = readings_text() else {
        eprintln!("SKIP：本機沒有 bopomola 讀音檔，略過兩條輸入路徑的等價檢查");
        return;
    };
    let from_readings = bopomola_cases_from_readings(&raw);
    let from_fixture = bopomola_cases_from_fixture();
    assert_eq!(from_readings.len(), from_fixture.len());
    for (want, got) in from_readings.iter().zip(&from_fixture) {
        assert_eq!(want.id, got.id);
        assert_eq!(
            want.tokens, got.tokens,
            "{}：fixture 的按鍵應與讀音檔推導的相同",
            want.id
        );
        assert_eq!(
            want.goal, got.goal,
            "{}：目標句應與讀音檔的 surface 相同",
            want.id
        );
    }
}
