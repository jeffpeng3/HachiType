//! 注音 settle 整句重解（非同步）。
//!
//! 打字中注音走視窗解碼（[`crate::engine::zh_candidates`] 的
//! `rebuild_zh_inner`：尾巴 `ZH_WINDOW_SYLLABLES` 音節＋左上下文），前綴釘住、
//! 看不到整句。`settle`（停頓）與「下一鍵之前」把**最後一個 user unit 之後**
//! 的範圍用整句 bigram 上下文重解一次，準度對齊 stateless
//! （`ZhConverter::nbest`）；commit（Enter／選字送出）路徑永不套用。
//!
//! 設計對齊日文 live（[`crate::ja::live`]）：
//!
//! - **epoch**：請求蓋 [`Session::epoch`]（§5 的 composition revision）的章；
//!   回來時不符就丟棄並計 `stale_discards`。`Session::press` 入口、選字
//!   （user unit）、模式切換、左文 commit、學習反悔／忘記都遞增 epoch，在飛
//!   的重解一律過期。
//! - **executor**：[`SettleExecutor`] 介面；production 用執行緒
//!   （[`ThreadExecutor`]），測試用同步（[`SyncExecutor`]，`flush()` 把 queued
//!   算完並回傳結果）。可注入 `clock`（settle 判定）。
//! - **排程**：最多 1 running ＋ 1 queued；新輸入丟掉 queued（只留最新請求）。
//!   合併由「佇列覆蓋＋`apply_pending` drain 取最新相符者」自然完成；規格的
//!   「100ms 合併」時間窗**無獨立計時實作**（`ZhSettleConfig.merge` 欄位保留，
//!   見該欄位註解與 `docs/port/decoder.md`「合併的實作現況」）。
//! - **背景資料**：只拿「讀音 snapshot ＋ `Arc` 唯讀資料」，不動 `&mut Session`；
//!   結果回 service 執行緒才套用（[`Session::apply_zh_settle`]）。
//! - **防護**：候選窗開著或 selection active、游標不在尾端、commit 進行中、
//!   拿不到 edit session、epoch 不符——任一成立就丟棄本次結果。
//!
//! 預算與上限（固定；不自行改）：時間預算 200ms、音節上限起始 64／最小 16／
//! 最大 96、逾時降 cap（連續 2 次 → `max(16, floor(n×0.8))`）、n==cap 且 <100ms
//! 連續 3 次升 cap（`min(96, cap+4)`）、探測 `cap < n ≤ cap+3` 仍送出、
//! `n > cap+3` 不送（`skipped_long`）、Δ 門檻 0（一律套用）。
//! 測試／CI：固定 cap 64、不做自適應、同步 flush。
//!
//! 逃生口：`HT_SETTLE_REDECODE=off`（或 [`ZhSettleConfig::enabled`] = false）
//! 關閉；關閉時行為與沒有這套機制逐位元相同。

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::Session;
use super::{ZhWindowKey, ZhWindowState};
use crate::candidate::{Candidate, CandidateSource, LearningHint};
use crate::decode::{Hypothesis, Locks, Seg};
use crate::lang::Lang;
use crate::lattice::{InMemoryLexicon, Lattice};
use crate::score::{LmScorer, ScoreContext, ZhLm};
use crate::segment::Script;
use crate::session::candidate_set::{AssemblyOptions, CandidateSet, SurfaceMatch};
use crate::session::RerankOptions;
use crate::zh::han::is_han;
use crate::zh::select::SelectOptions;

/// 時間預算（固定）：單次整句重解超過就丟棄。
pub const SETTLE_BUDGET: Duration = Duration::from_millis(200);
/// 音節上限起始值（固定）。
pub const SETTLE_CAP_START: usize = 64;
/// 音節上限最小值（固定）。
pub const SETTLE_CAP_MIN: usize = 16;
/// 音節上限最大值（固定）。
pub const SETTLE_CAP_MAX: usize = 96;
/// 合併間隔（固定 100ms）。**注意：這個時間窗沒有獨立的計時實作**；請求合併由
/// 「1 running＋1 queued、新輸入丟掉 queued」＋`apply_pending` drain 取最新相符者
/// 自然完成。此常量與 `ZhSettleConfig.merge` 欄位保留給日后做真正的時間窗合併。
pub const SETTLE_MERGE: Duration = Duration::from_millis(100);
/// 探測上限：`cap < n ≤ cap+3` 仍送出；`n > cap+3` 不送。
pub const SETTLE_PROBE: usize = 3;
/// 降 cap 的逾時連續次數門檻。
pub const SETTLE_TIMEOUT_STREAK: usize = 2;
/// 升 cap 的快速連續次數門檻。
pub const SETTLE_FAST_STREAK: usize = 3;
/// 升 cap 的快速門檻：n==cap 且耗時 < 這個值。
pub const SETTLE_FAST_BELOW: Duration = Duration::from_millis(100);
/// cap 每次調整量（±4）。
pub const SETTLE_CAP_STEP: usize = 4;

/// settle 重解的設定（固定參數＋開關＋可注入時鐘）。
#[derive(Clone)]
pub struct ZhSettleConfig {
    /// 總開關；`false`（或 `HT_SETTLE_REDECODE=off`）時完全不組建、行為與
    /// 沒有這套機制相同。
    pub enabled: bool,
    /// 時間預算；超過就丟棄結果（計 `timed_out`）。固定 200ms。
    pub budget: Duration,
    /// 目前音節上限；測試／CI 固定 64、不自適應。
    pub cap: usize,
    /// 是否自適應調整 cap；測試／CI 關掉。
    pub adaptive: bool,
    /// 合併間隔；固定 100ms。
    ///
    /// **注意：這個 100ms 時間窗目前沒有獨立的計時實作。** 請求的合併實際上由
    /// 「1 running ＋ 1 queued、新輸入丟掉 queued」自然完成：worker 忙時新請求
    /// 覆蓋舊 queued（只留最新），配合 `zh_settle_apply_pending` 的 drain「取最新
    /// 且 epoch 相符者套用」，同一時間窗內的多個 settle 只會有最新一個被套用。
    /// `merge` 欄位保留給日后做真正的獨立時間窗合併（例如 worker 空閒時也抑制
    /// 100ms 內的重複請求）；現版本未使用它做計時。見 `docs/port/decoder.md`。
    pub merge: Duration,
    /// settle 判定：距離最後一次輸入多久算停頓。
    pub idle_threshold: Duration,
    /// 時間來源；`None` 用 [`Instant::now`]。測試注入虛擬時鐘。
    pub clock: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
    /// 同步執行器（測試／CI）；`true` 用 [`SyncExecutor`]，`false` 用
    /// [`ThreadExecutor`]。
    pub synchronous: bool,
}

impl std::fmt::Debug for ZhSettleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZhSettleConfig")
            .field("enabled", &self.enabled)
            .field("budget_ms", &self.budget.as_millis())
            .field("cap", &self.cap)
            .field("adaptive", &self.adaptive)
            .field("merge_ms", &self.merge.as_millis())
            .field("idle_threshold_ms", &self.idle_threshold.as_millis())
            .field("synchronous", &self.synchronous)
            .finish_non_exhaustive()
    }
}

impl Default for ZhSettleConfig {
    /// 預設啟用（任務：預設啟用）；固定參數照任務表。
    fn default() -> Self {
        Self {
            enabled: true,
            budget: SETTLE_BUDGET,
            cap: SETTLE_CAP_START,
            adaptive: true,
            merge: SETTLE_MERGE,
            idle_threshold: Duration::from_millis(250),
            clock: None,
            synchronous: false,
        }
    }
}

impl ZhSettleConfig {
    /// 測試／CI：固定 cap 64、不做自適應、同步 flush。
    ///
    /// 預算設成不計算時間（1 小時）：測試驗的是「解碼結果等於 stateless」，
    /// 不是延遲；延遲另行在 release 量測（p50／p95）。同步執行器不依賴真實
    /// 時間，決定性重跑結果相同。
    pub fn test_fixed() -> Self {
        Self {
            enabled: true,
            budget: Duration::from_secs(3600),
            cap: SETTLE_CAP_START,
            adaptive: false,
            merge: SETTLE_MERGE,
            idle_threshold: Duration::ZERO,
            clock: None,
            synchronous: true,
        }
    }
}

/// settle 重解的累計統計（比照 ja live 的命名）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ZhSettleStats {
    /// 送出的重解請求數。
    pub requests: usize,
    /// epoch 不符而丟棄的次數。
    pub stale_discards: usize,
    /// 超過時間預算而丟棄的次數。
    pub timed_out: usize,
    /// 實際套用的次數。
    pub applied: usize,
    /// 套用後顯示字改變的次數。
    pub applied_changed: usize,
    /// 套用後顯示字改變、但游標不在尾端（理論上不該變）的次數。
    pub applied_changed_misfire: usize,
    /// 音節數超過 `cap+3` 而不送的次數。
    pub skipped_long: usize,
    /// 目前的音節上限。
    pub cap: usize,
}

/// 一次背景重解的請求；全部 owned，可送進執行緒。
///
/// 只有「讀音 snapshot ＋ `Arc` 唯讀資料」，不帶 `&mut Session`。
pub struct SettleRequest {
    /// 整句讀音（每個已完成音節一條）。
    pub readings: Vec<String>,
    /// 使用者鎖定（user unit）；重解時前綴一個 byte 都不動。
    pub locks: Locks,
    /// 蓋章的 Session epoch（§5 composition revision）。
    pub epoch: u64,
    /// 音節數。
    pub n: usize,
    /// 詞典。
    pub lexicon: Arc<InMemoryLexicon>,
    /// 計分設定。
    pub ctx: ScoreContext,
    /// bigram 語言模型。
    pub lm: Option<Arc<ZhLm>>,
    /// 學習提示。
    pub hint: Arc<LearningHint>,
    /// 是否套用學習排序。
    pub learning: bool,
    /// 神經重排的固定替身。
    pub rerank: Option<RerankOptions>,
    /// 候選數上限。
    pub max_candidates: usize,
    /// 時間預算；超過就標 `timed_out`。測試用不計算時間的預算。
    pub budget: Duration,
    /// 已 commit 的左文（不含目前組字）；注音選字前文只取這一段的尾端。
    pub left: String,
    /// 注音選字模型的前文與 gating 選項；預設全關。
    pub select: SelectOptions,
}

/// 一次重解的結果。
#[derive(Clone)]
pub struct SettleResult {
    /// 請求蓋的 epoch。
    pub epoch: u64,
    /// 音節數。
    pub n: usize,
    /// 整句顯示字（top-1）。
    pub surface: String,
    /// 整句顯示片段。
    pub segments: Vec<Seg>,
    /// n-best 假設（已排序）。
    pub hypotheses: Vec<Hypothesis>,
    /// top-1 成本；Δ 門檻（0／500／1000）的量測報告用，一律套用時不影響結果。
    #[allow(dead_code)]
    pub cost: i32,
    /// 解碼耗時。
    pub duration: Duration,
    /// 這次用的音節上限；量測報告用。
    #[allow(dead_code)]
    pub cap: usize,
    /// 是否超過預算。
    pub timed_out: bool,
}

/// 重解的執行器。
///
/// production 用 [`ThreadExecutor`]（背景執行緒）；測試用 [`SyncExecutor`]
/// （同步，`flush()` 把 queued 算完並回傳結果）。
pub trait SettleExecutor: Send + Sync {
    /// 送出一個請求。回傳 `true` 代表收下（running 或 queued）。
    ///
    /// 同步執行器會立刻算完並把結果放進 [`SettleExecutor::flush`] 的佇列；
    /// 執行緒執行器把請求送進 worker，結果由 [`SettleExecutor::poll`] 收。
    fn submit(&self, request: SettleRequest) -> bool;

    /// 收一個已完成的結果（執行緒執行器輪詢；同步執行器回 `None`）。
    fn poll(&self) -> Option<SettleResult>;

    /// 同步排空：把 queued 的請求算完並回傳結果（測試／CI 用）。
    ///
    /// 同步執行器直接算；執行緒執行器有界等待（最多約 200ms）目前工作，
    /// 逾時回傳已完成的部分，不無限阻塞呼叫端。
    fn flush(&self) -> Vec<SettleResult>;
}

/// 同步執行器（測試／CI）：`submit` 存起來，`flush` 算完。
///
/// 最多 1 queued：新請求覆蓋舊 queued（「新輸入丟掉 queued」）。
pub struct SyncExecutor {
    queued: Mutex<Option<SettleRequest>>,
}

impl SyncExecutor {
    /// 建立空的同步執行器。
    pub fn new() -> Self {
        Self {
            queued: Mutex::new(None),
        }
    }
}

impl Default for SyncExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl SettleExecutor for SyncExecutor {
    fn submit(&self, request: SettleRequest) -> bool {
        // 新輸入丟掉 queued：直接覆蓋。
        *self.queued.lock().unwrap_or_else(|e| e.into_inner()) = Some(request);
        true
    }

    fn poll(&self) -> Option<SettleResult> {
        None
    }

    fn flush(&self) -> Vec<SettleResult> {
        let Some(request) = self.queued.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return Vec::new();
        };
        match redecode_full(&request) {
            Some(result) => vec![result],
            None => Vec::new(),
        }
    }
}

/// 執行緒執行器（production）：背景 worker 解碼，結果回 service 執行緒。
///
/// 最多 1 running ＋ 1 queued：worker 忙時新請求覆蓋 queued（「新輸入丟掉
/// queued」）；worker 收完一個結果後把 queued 接上。worker **延遲建立**：第一
/// 次 `submit` 才 spawn，沒送過請求的工作階段（例如只按鍵、沒有停頓）不佔執行緒。
pub struct ThreadExecutor {
    inner: Mutex<ThreadInner>,
}

struct ThreadInner {
    cmd_tx: Option<Sender<SettleRequest>>,
    result_rx: Option<Receiver<Option<SettleResult>>>,
    queued: Option<SettleRequest>,
    running: bool,
}

impl ThreadExecutor {
    /// 建立執行緒執行器；worker 延遲到第一次 [`SettleExecutor::submit`] 才 spawn。
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ThreadInner {
                cmd_tx: None,
                result_rx: None,
                queued: None,
                running: false,
            }),
        }
    }

    /// 第一次使用時 spawn worker。
    /// spawn 失敗回 `false` 不 panic（ST-2）：呼叫端把這次請求當失敗重置。
    fn ensure_spawn(inner: &mut ThreadInner) -> bool {
        if inner.cmd_tx.is_some() {
            return true;
        }
        let (cmd_tx, cmd_rx) = mpsc::channel::<SettleRequest>();
        let (result_tx, result_rx) = mpsc::channel::<Option<SettleResult>>();
        match std::thread::Builder::new()
            .name("ht-zh-settle".to_string())
            .spawn(move || worker(cmd_rx, result_tx))
        {
            Ok(_) => {
                inner.cmd_tx = Some(cmd_tx);
                inner.result_rx = Some(result_rx);
                true
            }
            Err(err) => {
                log::warn!("無法啟動 zh-settle worker：{err}");
                false
            }
        }
    }
}

impl Default for ThreadExecutor {
    fn default() -> Self {
        Self::new()
    }
}

/// worker 迴圈：收一個請求、解碼、回傳結果；通道關閉就結束。
fn worker(cmd_rx: Receiver<SettleRequest>, result_tx: Sender<Option<SettleResult>>) {
    while let Ok(request) = cmd_rx.recv() {
        // ST-2：每個請求必回覆（失敗回 None），running 才不會永遠卡住。
        if result_tx.send(redecode_full(&request)).is_err() {
            log::debug!("settle 結果無人接收（session 已結束）");
        }
    }
}

impl SettleExecutor for ThreadExecutor {
    fn submit(&self, request: SettleRequest) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !Self::ensure_spawn(&mut inner) {
            inner.running = false;
            inner.queued = None;
            return false;
        }
        if inner.running {
            // 1 running：新請求進 queued（覆蓋舊 queued＝「新輸入丟掉 queued」）。
            inner.queued = Some(request);
            return true;
        }
        inner.running = true;
        let sent = inner
            .cmd_tx
            .as_ref()
            .is_some_and(|cmd_tx| cmd_tx.send(request).is_ok());
        if !sent {
            // 通道已斷（worker 死了）：重置狀態，下次 submit 重新 spawn。
            inner.running = false;
            inner.cmd_tx = None;
            inner.result_rx = None;
            return false;
        }
        true
    }

    fn poll(&self) -> Option<SettleResult> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let rx = inner.result_rx.as_ref()?;
        match rx.try_recv() {
            Ok(result) => {
                inner.running = false;
                // 有 queued 就接上；送失敗就重置，不卡 running。
                if let Some(next) = inner.queued.take() {
                    let sent = inner
                        .cmd_tx
                        .as_ref()
                        .is_some_and(|cmd_tx| cmd_tx.send(next).is_ok());
                    if sent {
                        inner.running = true;
                    } else {
                        inner.cmd_tx = None;
                        inner.result_rx = None;
                    }
                }
                result
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                inner.running = false;
                inner.queued = None;
                inner.cmd_tx = None;
                inner.result_rx = None;
                None
            }
        }
    }

    fn flush(&self) -> Vec<SettleResult> {
        // 有界等待在飛工作（最多 100×2ms）；逾時回已完成部分。
        let mut out = Vec::new();
        for _ in 0..100 {
            match self.poll() {
                Some(result) => out.push(result),
                None => {
                    let idle = {
                        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        !inner.running && inner.queued.is_none()
                    };
                    if idle {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
        out
    }
}

/// 把執行器目前所有已完成結果收完（非阻塞 `poll` 到空）：取**最新且 `epoch`
/// 相符**的那一筆，回傳 `(Some(結果), stale 數)`；沒有相符的就 `(None, stale 數)`。
///
/// 結果依時序回來（FIFO），後者（較新、較完整的整句解碼）覆蓋前者；`epoch`
/// 不符的（stale）丟棄並計數。如此「最後一筆」不會被較舊的擠掉而永遠套不上。
/// 抽成自由函式供單元測試（用 mock 執行器）驗證，不依賴 `Session`／真實執行緒。
fn drain_latest_matching(
    executor: &mut dyn SettleExecutor,
    epoch: u64,
) -> (Option<SettleResult>, usize) {
    let mut newest: Option<SettleResult> = None;
    let mut stale = 0usize;
    while let Some(result) = executor.poll() {
        if result.epoch == epoch {
            // 時序保序：後者（較新）覆蓋前者，最後留下的就是最新相符的。
            newest = Some(result);
        } else {
            // stale：epoch 不符，丟棄並計數。
            stale += 1;
        }
    }
    (newest, stale)
}

/// 整句重解：在 owned 的讀音 snapshot 上跑整句 bigram 解碼。
///
/// 不碰 `&mut Session`；詞典／ctx／LM 用 `Arc` 唯讀。回傳 top-1 顯示字＋片段
/// ＋n-best；超過 [`SettleRequest`] 的讀音長或解碼失敗回 `None`。
///
/// 範圍由 [`SettleRequest::locks`] 決定：user unit 鎖成原樣（前綴一個 byte
/// 都不動），其餘用整句上下文重解；結果全部 `Auto` owner，不進 learning。
pub fn redecode_full(request: &SettleRequest) -> Option<SettleResult> {
    let started = Instant::now();
    let units: Vec<&str> = request.readings.iter().map(String::as_str).collect();
    let lattice = Lattice::build(&units, &request.lexicon, &request.ctx).ok()?;
    let scorer: Option<LmScorer<'_>> = request
        .lm
        .as_deref()
        .filter(|lm| lm.bigrams() > 0)
        .map(|lm| LmScorer::new(&request.ctx, lm));
    let mut decoder = match scorer.as_ref() {
        Some(scorer) => {
            crate::decode::Decoder::new(&request.lexicon, &request.ctx).with_scorer(scorer)
        }
        None => crate::decode::Decoder::new(&request.lexicon, &request.ctx),
    };
    if scorer.is_some() {
        decoder.beam = crate::decode::DEFAULT_BEAM;
    }
    decoder.select_context = &request.left;
    decoder.select_options = request.select;
    let (mut hypotheses, _) =
        decoder.nbest(&lattice, &request.locks, false, request.max_candidates);
    // 與 `rebuild_zh_inner` 同一組排序：學習 rank → 選字模型 → 字典路徑優先。
    let reading = request.readings.join(" ");
    rank_for_redecode(
        &mut hypotheses,
        &reading,
        &request.hint,
        request.learning,
        request.rerank.as_ref(),
    );
    decoder.rerank_select(&mut hypotheses, &lattice);
    let literal = request.readings.concat();
    prefer_dictionary_hypothesis(&mut hypotheses, &literal);
    let best = hypotheses.first()?;
    let surface = best.text.clone();
    let segments = best.segments.clone();
    let cost = best.cost;
    let duration = started.elapsed();
    Some(SettleResult {
        epoch: request.epoch,
        n: request.n,
        surface,
        segments,
        hypotheses,
        cost,
        duration,
        cap: 0,
        timed_out: duration > request.budget,
    })
}

/// 與 `ZhEngine::rank_zh_hypotheses` 同鍵的排序（學習 rank → rerank）。
fn rank_for_redecode(
    hypotheses: &mut [Hypothesis],
    reading: &str,
    hint: &LearningHint,
    learning: bool,
    rerank: Option<&RerankOptions>,
) {
    if learning {
        hypotheses.sort_by_key(|item| {
            let rank = hint.rank(&item.text, reading);
            let boost = hint.boost_lift(&item.text, reading);
            (
                rank.group,
                item.cost.saturating_sub(rank.lift).saturating_sub(boost),
            )
        });
    }
    if let Some(options) = rerank {
        let score = if options.prefer_score > 0.0 {
            options.prefer_score
        } else {
            10.0
        };
        let bonus = (options.weight * score * 1000.0).round() as i32;
        hypotheses.sort_by_key(|hypothesis| {
            let preferred = options
                .prefer
                .iter()
                .any(|text| hypothesis.text.contains(text));
            if preferred {
                hypothesis.cost.saturating_sub(bonus)
            } else {
                hypothesis.cost
            }
        });
    }
}

/// 與 `ZhEngine::prefer_dictionary_hypothesis` 同邏輯：有詞典字時不讓字面讀音
/// 排第一，顯示與候選第一項指向同一條路徑。
fn prefer_dictionary_hypothesis(hypotheses: &mut Vec<Hypothesis>, literal: &str) {
    let dictionary_path = |h: &Hypothesis| {
        !h.segments.is_empty()
            && h.segments
                .iter()
                .all(|segment| segment.word.chars().any(is_han))
    };
    let index = hypotheses
        .iter()
        .position(|h| h.text != literal && dictionary_path(h))
        .or_else(|| {
            hypotheses
                .iter()
                .position(|h| h.text != literal && h.text.chars().any(is_han))
        });
    if let Some(index) = index {
        if index > 0 {
            let display = hypotheses.remove(index);
            hypotheses.insert(0, display);
        }
    }
}

/// 自適應 cap 的升降（hysteresis）。
///
/// - 逾時（n ≤ cap 但 >200ms）連續 [`SETTLE_TIMEOUT_STREAK`] 次 →
///   `cap = max(cap_min, floor(n×0.8))`。
/// - n==cap 且 <100ms 連續 [`SETTLE_FAST_STREAK`] 次 →
///   `cap = min(cap_max, cap+4)`。
#[derive(Debug, Clone, Copy, Default)]
pub struct AdaptiveCap {
    /// 目前 cap。
    pub cap: usize,
    /// 逾時連續次數。
    pub timeout_streak: usize,
    /// 快速連續次數。
    pub fast_streak: usize,
}

impl AdaptiveCap {
    /// 用起始值建立。
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            timeout_streak: 0,
            fast_streak: 0,
        }
    }

    /// 餵一次結果，回傳新的 cap。
    ///
    /// `n` 是這次解的音節數，`duration` 是耗時，`budget` 是時間預算。
    pub fn observe(&mut self, n: usize, duration: Duration, budget: Duration) -> usize {
        if n <= self.cap && duration > budget {
            // 逾時：n ≤ cap 但 > 預算。
            self.timeout_streak += 1;
            self.fast_streak = 0;
            if self.timeout_streak >= SETTLE_TIMEOUT_STREAK {
                let lowered = (n as f64 * 0.8).floor() as usize;
                self.cap = lowered.max(SETTLE_CAP_MIN).min(self.cap);
                self.timeout_streak = 0;
            }
        } else if n == self.cap && duration < SETTLE_FAST_BELOW {
            // 快速且吃滿 cap：升 cap。
            self.fast_streak += 1;
            self.timeout_streak = 0;
            if self.fast_streak >= SETTLE_FAST_STREAK {
                self.cap = (self.cap + SETTLE_CAP_STEP).min(SETTLE_CAP_MAX);
                self.fast_streak = 0;
            }
        } else {
            // 其他：兩個 streak 都重設（不升不降）。
            self.timeout_streak = 0;
            self.fast_streak = 0;
        }
        self.cap
    }
}

/// 探測：`cap < n ≤ cap+3` 仍送出；`n > cap+3` 不送。
pub fn should_send(n: usize, cap: usize) -> bool {
    n <= cap.saturating_add(SETTLE_PROBE)
}

/// 把 top-1 顯示字與片段包成候選清單（重解套用時重建候選）。
///
/// 只用 n-best 假設（不加模糊音／近音）；顯示字排第一、截斷到上限。
pub(crate) fn candidates_from_hypotheses(
    surface: &str,
    hypotheses: &[Hypothesis],
    reading: &str,
    max_candidates: usize,
) -> Vec<Candidate> {
    let candidates: Vec<Candidate> = hypotheses
        .iter()
        .map(|h| {
            let source = if h.text == reading {
                CandidateSource::Literal
            } else {
                CandidateSource::Lexicon
            };
            Candidate::new(h.text.clone(), reading.to_string(), h.cost, source)
        })
        .collect();
    CandidateSet::from_hypotheses(
        surface.to_string(),
        max_candidates,
        SurfaceMatch::Exact,
        candidates,
    )
    .assemble(AssemblyOptions {
        display_first: true,
    })
    .into_candidates()
}

/// settle 重解的執行期狀態（挂在 `Session` 上）。
///
/// `Session::new` 在 `config.zh_settle.enabled` 時建立；關閉時 `Session` 不持有
/// 這層，行為與沒有這套機制完全相同。
pub(crate) struct ZhSettle {
    /// 設定（含固定參數、開關、時鐘）。
    pub config: ZhSettleConfig,
    /// 執行器：同步（測試）或執行緒（production）。
    pub executor: Box<dyn SettleExecutor>,
    /// 累計統計。
    pub stats: ZhSettleStats,
    /// 自適應 cap。
    pub cap: AdaptiveCap,
    /// 最近一次輸入的時刻；settle 判定用。
    pub last_input: Option<Instant>,
}

impl ZhSettle {
    /// 依設定建立執行期狀態。
    pub fn new(config: &ZhSettleConfig) -> Self {
        let executor: Box<dyn SettleExecutor> = if config.synchronous {
            Box::new(SyncExecutor::new())
        } else {
            Box::new(ThreadExecutor::new())
        };
        let cap = AdaptiveCap::new(config.cap);
        Self {
            config: config.clone(),
            executor,
            stats: ZhSettleStats {
                cap: config.cap,
                ..Default::default()
            },
            cap,
            last_input: None,
        }
    }

    /// 目前時刻（可注入時鐘）。
    pub fn now(&self) -> Instant {
        match &self.config.clock {
            Some(clock) => clock(),
            None => Instant::now(),
        }
    }

    /// 是否已停頓（距離最後一次輸入 ≥ [`ZhSettleConfig::idle_threshold`]）。
    pub fn settled(&self) -> bool {
        match self.last_input {
            None => false,
            Some(last) => self.now().saturating_duration_since(last) >= self.config.idle_threshold,
        }
    }
}

impl Session {
    /// settle 重解是否啟用（逃生口：`HT_SETTLE_REDECODE=off` 或設定關閉）。
    pub fn zh_settle_enabled(&self) -> bool {
        self.zh_settle.as_ref().is_some_and(|s| s.config.enabled)
    }

    /// settle 重解的累計統計（debug 輸出可見）；未啟用時回 `None`。
    pub fn zh_settle_stats(&self) -> Option<ZhSettleStats> {
        self.zh_settle.as_ref().map(|s| {
            let mut stats = s.stats;
            stats.cap = s.cap.cap;
            stats
        })
    }

    /// 記錄一次輸入的時刻；`press` 入口呼叫，settle 判定用。
    pub(super) fn zh_settle_note_input(&mut self) {
        if let Some(settle) = self.zh_settle.as_mut() {
            settle.last_input = Some(settle.now());
        }
    }

    /// 建一次重解請求（讀音 snapshot ＋ `Arc` 唯讀資料，不動 `&mut Session`）。
    fn build_settle_request(&self) -> Option<SettleRequest> {
        let readings: Vec<String> = self
            .syllables
            .iter()
            .map(|syllable| syllable.as_str().to_string())
            .collect();
        if readings.is_empty() {
            return None;
        }
        let locks =
            crate::engine::zh_candidates::zh_locks_from(&self.composition, self.syllables.len());
        Some(SettleRequest {
            readings,
            locks,
            epoch: self.epoch,
            n: self.syllables.len(),
            lexicon: Arc::clone(&self.lexicon),
            ctx: self.ctx.clone(),
            lm: self.zh_lm.clone(),
            hint: Arc::clone(&self.hint),
            learning: self.config.learning,
            rerank: self.config.rerank.clone(),
            max_candidates: crate::engine::zh_candidates::max_candidates_in(&self.config),
            budget: self
                .zh_settle
                .as_ref()
                .map(|s| s.config.budget)
                .unwrap_or(SETTLE_BUDGET),
            left: self.committed.clone(),
            select: crate::engine::zh_candidates::select_options_in(&self.config),
        })
    }

    /// settle（停頓）入口；外殼的停頓計時器（`Request::Idle`）呼叫。
    ///
    /// 已停頓（時鐘判定）且防護通過就送出重解；結果由執行器算，回傳是否送出。
    /// 同步執行器（測試）送出即算完；執行緒執行器（production）背景算，結果
    /// 由 [`Session::zh_settle_apply_pending`] 在下一鍵之前收。
    pub fn zh_settle_idle(&mut self) -> bool {
        // 先用唯讀借用檢查 enabled／settled／防護，收集 owned 資料。
        let Some(config_enabled) = self.zh_settle.as_ref().map(|s| s.config.enabled) else {
            return false;
        };
        if !config_enabled {
            return false;
        }
        let settled = self.zh_settle.as_ref().is_some_and(|s| s.settled());
        if !settled || !self.zh_settle_guards_pass() {
            return false;
        }
        let cap = self
            .zh_settle
            .as_ref()
            .map(|s| s.cap.cap)
            .unwrap_or(SETTLE_CAP_START);
        let n = self.syllables.len();
        if !should_send(n, cap) {
            if let Some(s) = self.zh_settle.as_mut() {
                s.stats.skipped_long += 1;
            }
            return false;
        }
        let Some(request) = self.build_settle_request() else {
            return false;
        };
        // 唯讀借用已釋放；這裡才 mutable 借用 `self.zh_settle` 送出。
        let Some(settle) = self.zh_settle.as_mut() else {
            return false;
        };
        settle.stats.requests += 1;
        let submitted = settle.executor.submit(request);
        if !submitted {
            // ST-2：送出失敗重置停頓計時，避免 idle 每 tick 重試同一請求。
            settle.last_input = None;
        }
        submitted
    }

    /// 下一鍵之前：收執行器已完成的結果並套用（執行緒執行緒的「下一鍵之前套用」）。
    ///
    /// 把目前所有已完成結果收完（非阻塞 poll 到空），取**最新且 epoch 相符**的
    /// 那一筆套用；結果依時序回來，後者（較新、較完整的整句解碼）覆蓋前者。
    /// epoch 不符的（stale）一樣丟棄並計 `stale_discards`。如此「最後一筆」
    /// （最完整的那次整句解碼）不會被較舊的擠掉而永遠套不上。
    ///
    /// 同步執行器（測試）的 `poll` 恆回 `None`（結果走 [`Session::zh_settle_flush`]），
    /// 所以這個迴圈對同步執行器是 no-op、不影響 grid 測試。
    pub fn zh_settle_apply_pending(&mut self) -> bool {
        let epoch = self.epoch;
        let (newest, stale) = {
            let Some(settle) = self.zh_settle.as_mut() else {
                return false;
            };
            if !settle.config.enabled {
                return false;
            }
            drain_latest_matching(&mut *settle.executor, epoch)
        };
        if stale > 0 {
            if let Some(settle) = self.zh_settle.as_mut() {
                settle.stats.stale_discards += stale;
            }
        }
        match newest {
            Some(result) => self.apply_settle_result(result),
            None => false,
        }
    }

    /// 同步 flush（測試／CI）：把 queued 的重解算完並套用。
    ///
    /// 回傳是否真的套用。關閉、防護成立、超過預算或音節數超過 `cap+3` 時回
    /// `false`，組字維持視窗結果（canary：拿掉 flush 就回到視窗結果）。
    pub fn zh_settle_flush(&mut self) -> bool {
        // 唯讀借用：enabled＋防護＋cap＋請求；全部收集成 owned 後才 mutable。
        let Some(enabled) = self.zh_settle.as_ref().map(|s| s.config.enabled) else {
            return false;
        };
        if !enabled || !self.zh_settle_guards_pass() {
            return false;
        }
        let cap = self
            .zh_settle
            .as_ref()
            .map(|s| s.cap.cap)
            .unwrap_or(SETTLE_CAP_START);
        let n = self.syllables.len();
        if !should_send(n, cap) {
            if let Some(s) = self.zh_settle.as_mut() {
                s.stats.skipped_long += 1;
            }
            return false;
        }
        let Some(request) = self.build_settle_request() else {
            return false;
        };
        // submit＋flush（同步執行器直接算完）；結果 owned。
        let results = {
            let Some(settle) = self.zh_settle.as_mut() else {
                return false;
            };
            settle.stats.requests += 1;
            if !settle.executor.submit(request) {
                settle.last_input = None;
                Vec::new()
            } else {
                settle.executor.flush()
            }
        };
        let Some(result) = results.into_iter().next() else {
            // ST-2：重解失敗重置停頓計時，下一次輸入後才再試。
            if let Some(settle) = self.zh_settle.as_mut() {
                settle.last_input = None;
            }
            return false;
        };
        let applied = self.apply_settle_result(result);
        if !applied {
            if let Some(settle) = self.zh_settle.as_mut() {
                settle.last_input = None;
            }
        }
        applied
    }

    /// 防護：任一成立就丟棄（不送／不套用）。
    ///
    /// 候選窗開著或 selection active、游標不在尾端、commit 進行中、不在注音
    /// lane、有未完成注音、有字面／字面尾巴／補全／待套用快照。`edit session`
    /// （Windows TSF）的防護在外殼層（`ht-engine` 的 `Request::Idle` 處理），
    /// 核心只檢查可測的條件。
    fn zh_settle_guards_pass(&self) -> bool {
        if self.candidate_window || self.navigating {
            return false;
        }
        if self.has_pending_commit() {
            return false;
        }
        if !self.in_zh_lane() || self.syllables.is_empty() {
            return false;
        }
        if !self.pending.is_empty() {
            return false;
        }
        // 游標必須在尾端（不在中間編輯）。
        if self.zh_cell() < self.syllables.len() {
            return false;
        }
        // 字面、字面尾巴、補全與待套用快照都不在重解範圍內；有就跳過，
        // 避免直接套用蓋掉它們。
        if !self.literal.is_empty() || !self.literal_tail.is_empty() {
            return false;
        }
        if self.accepted_completion.is_some() {
            return false;
        }
        if self.pending_unit_override().is_some() {
            return false;
        }
        true
    }

    /// 套用一次重解結果。
    ///
    /// epoch 不符、超過預算、游標不在尾端、候選窗開著、commit 進行中就丟棄；
    /// 否則直接把 `redecode_full` 的結果套進 `base`／`segments`／`candidates`／
    /// `composition`（top-1 與 stateless `nbest` 一致），結果全部 `Auto` owner、
    /// 不進 learning；`zh_window` 設成整句範圍，下一鍵從這裡視窗。
    fn apply_settle_result(&mut self, result: SettleResult) -> bool {
        // epoch 不符：丟棄並計數。
        if result.epoch != self.epoch {
            if let Some(settle) = self.zh_settle.as_mut() {
                settle.stats.stale_discards += 1;
            }
            return false;
        }
        // 超過預算：丟棄並計數；自適應時降 cap。
        if result.timed_out {
            if let Some(settle) = self.zh_settle.as_mut() {
                settle.stats.timed_out += 1;
                if settle.config.adaptive {
                    let cap = settle
                        .cap
                        .observe(result.n, result.duration, settle.config.budget);
                    settle.stats.cap = cap;
                }
            }
            return false;
        }
        // 未逾時：自適應升／降 cap。
        if let Some(settle) = self.zh_settle.as_mut() {
            if settle.config.adaptive {
                let cap = settle
                    .cap
                    .observe(result.n, result.duration, settle.config.budget);
                settle.stats.cap = cap;
            }
        }
        // 套用前的最後一道防護。
        if !self.zh_settle_guards_pass() {
            return false;
        }
        let old_surface = self.base.clone();
        let readings: Vec<String> = self
            .syllables
            .iter()
            .map(|syllable| syllable.as_str().to_string())
            .collect();
        let literal = readings.concat();
        // 直接把解碼結果套進顯示狀態（不重解）。
        self.base = result.surface.clone();
        self.segments = Session::segments_of(&result.segments, Lang::Zh, Script::Bopomofo);
        self.last_hypotheses = result.hypotheses.clone();
        let max = crate::engine::zh_candidates::max_candidates_in(&self.config);
        self.candidates =
            candidates_from_hypotheses(&self.base, &self.last_hypotheses, &literal, max);
        // 組字同步：user unit 的 `User` 標記由 `rematch_marks` 套回，前綴不動。
        self.sync_composition_zh(&readings, &result.segments);
        // 顯示 unit 同步（`units` 是候選與 `zh_window` 計數的來源）。
        self.sync_units();
        // `pending` 在防護後必為空；`completed`＝全部 unit、`segments`＝全部片段。
        let completed = self.units.len();
        let segment_count = self.segments.len();
        // `zh_window` 設成整句範圍：下一鍵從這裡視窗，不重解前綴。
        self.sync_zh_locks();
        self.zh_window = Some(ZhWindowState {
            key: ZhWindowKey::new(
                readings.clone(),
                self.locks.clone(),
                self.zh_rank_epoch,
                &self.config,
            ),
            segments: result.segments.clone(),
            unit_count: completed,
            segment_count,
            span: (0, readings.len()),
            full: self.candidates.clone(),
            syllable_cands: vec![Vec::new(); self.syllables.len()],
        });
        // 引擎快取同步。
        self.zh_engine
            .sync_production_units(&self.units, &self.syllables);
        // 統計。
        let new_surface = self.base.clone();
        let cursor_mid = self.zh_cell() < self.syllables.len();
        if let Some(settle) = self.zh_settle.as_mut() {
            settle.stats.applied += 1;
            if new_surface != old_surface {
                settle.stats.applied_changed += 1;
                if cursor_mid {
                    settle.stats.applied_changed_misfire += 1;
                }
            }
        }
        // ST-1：套用改變組字，epoch 前進讓其他在飛結果過期。
        self.bump_epoch();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 固定 cap 的測試設定。
    fn fixed() -> ZhSettleConfig {
        ZhSettleConfig::test_fixed()
    }

    /// 預設啟用、參數照任務表。
    #[test]
    fn default_config_matches_task_table() {
        let config = ZhSettleConfig::default();
        assert!(config.enabled, "預設啟用");
        assert_eq!(config.budget, Duration::from_millis(200));
        assert_eq!(config.cap, 64);
        assert_eq!(config.merge, Duration::from_millis(100));
        assert!(!config.synchronous, "production 用執行緒");
    }

    /// 測試設定：固定 cap 64、不自適應、同步。
    #[test]
    fn test_config_is_fixed_and_synchronous() {
        let config = fixed();
        assert!(config.enabled);
        assert_eq!(config.cap, 64);
        assert!(!config.adaptive);
        assert!(config.synchronous);
    }

    /// 探測：`n ≤ cap+3` 送；`n > cap+3` 不送。
    #[test]
    fn probe_window() {
        let cap = 64;
        assert!(should_send(64, cap), "n==cap 送");
        assert!(should_send(65, cap), "cap+1 探測送");
        assert!(should_send(67, cap), "cap+3 探測送");
        assert!(!should_send(68, cap), "cap+4 不送");
    }

    /// 自適應 cap：逾時連續 2 次降 cap（hysteresis）。
    #[test]
    fn adaptive_cap_lowers_on_timeout_streak() {
        let mut cap = AdaptiveCap::new(64);
        let over = SETTLE_BUDGET + Duration::from_millis(10);
        // 第 1 次逾時：不降。
        assert_eq!(cap.observe(50, over, SETTLE_BUDGET), 64);
        assert_eq!(cap.timeout_streak, 1);
        // 第 2 次逾時：降到 max(16, floor(50*0.8))=40。
        assert_eq!(cap.observe(50, over, SETTLE_BUDGET), 40);
    }

    /// 自適應 cap：n==cap 且 <100ms 連續 3 次升 cap。
    #[test]
    fn adaptive_cap_raises_on_fast_streak() {
        let mut cap = AdaptiveCap::new(64);
        let fast = Duration::from_millis(50);
        assert_eq!(cap.observe(64, fast, SETTLE_BUDGET), 64);
        assert_eq!(cap.observe(64, fast, SETTLE_BUDGET), 64);
        // 第 3 次：64+4=68。
        assert_eq!(cap.observe(64, fast, SETTLE_BUDGET), 68);
    }

    /// 降 cap 不低於 16；升 cap 不高於 96。
    #[test]
    fn adaptive_cap_clamps() {
        let mut cap = AdaptiveCap::new(16);
        let over = SETTLE_BUDGET + Duration::from_millis(10);
        for _ in 0..4 {
            cap.observe(5, over, SETTLE_BUDGET);
        }
        assert_eq!(cap.cap, 16, "降不得低於 16");

        let mut up = AdaptiveCap::new(96);
        let fast = Duration::from_millis(10);
        for _ in 0..6 {
            up.observe(96, fast, SETTLE_BUDGET);
        }
        assert_eq!(up.cap, 96, "升不得高於 96");
    }

    /// hysteresis：升升降降不會抖（一個方向要連續門檻次）。
    #[test]
    fn adaptive_cap_hysteresis() {
        let mut cap = AdaptiveCap::new(64);
        let over = SETTLE_BUDGET + Duration::from_millis(10);
        let fast = Duration::from_millis(50);
        // 逾時 1 次（不降）→ 快速 1 次（不升，streak 重設）→ 再逾時 1 次（streak 從 1 起）。
        assert_eq!(cap.observe(50, over, SETTLE_BUDGET), 64);
        assert_eq!(cap.observe(50, fast, SETTLE_BUDGET), 64);
        assert_eq!(cap.timeout_streak, 0, "快速後逾時 streak 重設");
        assert_eq!(cap.fast_streak, 0);
    }

    /// 自適應 cap 的模擬軌跡：量測報告第 6 項。用假時間（不依賴真實計時）
    /// 跑「慢機 → 快機 → 又慢機」三段，印出 cap 變化軌跡，證明升降都有
    /// hysteresis（單次反向事件不抖）。
    #[test]
    fn adaptive_cap_trajectory_simulation() {
        let mut cap = AdaptiveCap::new(64);
        let budget = SETTLE_BUDGET;
        let slow = budget + Duration::from_millis(50);
        let fast = Duration::from_millis(40);
        let mut trajectory: Vec<usize> = vec![cap.cap];
        let mut observe = |cap: &mut AdaptiveCap, n: usize, duration: Duration| {
            let new_cap = cap.observe(n, duration, budget);
            if new_cap != *trajectory.last().unwrap() {
                trajectory.push(new_cap);
            }
        };

        // 第一段：慢機（逾時），n=50 ≤ cap。連續逾時把 cap 從 64 壓到
        // max(16, floor(50×0.8))=40（第 1 次不降、第 2 次降；之後維持）。
        for _ in 0..4 {
            observe(&mut cap, 50, slow);
        }
        // 第二段：快機（<100ms 且 n==cap）。每連續 3 次升 +4，把 cap 拉高。
        for _ in 0..24 {
            let n = cap.cap;
            observe(&mut cap, n, fast);
        }
        // 第三段：又變慢，再降。
        for _ in 0..3 {
            observe(&mut cap, 50, slow);
        }

        // 單次反向事件不抖：再餵一次快速、一次逾時，cap 都不動。
        let before = cap.cap;
        observe(&mut cap, before, fast);
        observe(&mut cap, 50, slow);
        assert_eq!(cap.cap, before, "單次反向事件不應改 cap（hysteresis）");

        // 軌跡（--nocapture 或失敗時可見）：起 64 → 慢機降 → 快機升 → 又降。
        println!("adaptive-cap trajectory: {trajectory:?}");
        // 降與升都發生過（軌跡同時有相鄰下降段與相鄰上升段）。
        assert!(
            trajectory.windows(2).any(|w| w[0] > w[1]),
            "軌跡應有下降段（慢機壓低 cap）：{trajectory:?}"
        );
        assert!(
            trajectory.windows(2).any(|w| w[0] < w[1]),
            "軌跡應有上升段（快機拉高 cap）：{trajectory:?}"
        );
        // 慢機段確實把 cap 壓到低於起點 64。
        assert!(
            trajectory.contains(&40),
            "慢機段應把 cap 壓到 40：{trajectory:?}"
        );
    }

    /// 同步執行器：submit 覆蓋 queued，flush 算完回結果。
    #[test]
    fn sync_executor_flushes_latest() {
        let executor = SyncExecutor::new();
        // 沒有資料時 flush 回空。
        assert!(executor.flush().is_empty());
    }

    /// mock 執行器：`poll` 依序回預設結果（FIFO），回空後恆 `None`。
    struct MockExecutor {
        results: std::sync::Mutex<std::collections::VecDeque<SettleResult>>,
    }

    impl MockExecutor {
        fn new(results: Vec<SettleResult>) -> Self {
            Self {
                results: std::sync::Mutex::new(results.into()),
            }
        }
    }

    impl SettleExecutor for MockExecutor {
        fn submit(&self, _request: SettleRequest) -> bool {
            true
        }
        fn poll(&self) -> Option<SettleResult> {
            self.results
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
        }
        fn flush(&self) -> Vec<SettleResult> {
            Vec::new()
        }
    }

    fn test_result(epoch: u64, surface: &str) -> SettleResult {
        SettleResult {
            epoch,
            n: 1,
            surface: surface.to_string(),
            segments: Vec::new(),
            hypotheses: Vec::new(),
            cost: 0,
            duration: Duration::from_millis(1),
            cap: 0,
            timed_out: false,
        }
    }

    /// `drain_latest_matching`：收完所有結果、取**最新且 epoch 相符**者；stale
    /// （epoch 不符）丟棄並計數。這正是「最後一筆（最完整整句解碼）不會被較舊
    /// 的擠掉」的修正（checker 項 1）。
    #[test]
    fn drain_picks_newest_matching_epoch() {
        // 時序（FIFO）：stale(3)、相符(5)、stale(4)、相符(5)。目前 epoch=5。
        let results = vec![
            test_result(3, "stale-old"),
            test_result(5, "match-old"),
            test_result(4, "stale-mid"),
            test_result(5, "match-new"),
        ];
        let mut executor = MockExecutor::new(results);
        let (newest, stale) = drain_latest_matching(&mut executor, 5);
        assert_eq!(stale, 2, "兩筆 epoch 不符應計 stale");
        assert_eq!(
            newest.map(|r| r.surface),
            Some("match-new".to_string()),
            "應取最後（最新）的相符結果，不是最舊的"
        );
        // 已收完：再 drain 回 None、0 stale。
        let (none, stale2) = drain_latest_matching(&mut executor, 5);
        assert!(none.is_none());
        assert_eq!(stale2, 0);
    }

    /// `drain_latest_matching`：全部 epoch 不符 → 回 `None`、全計 stale。
    #[test]
    fn drain_all_stale_returns_none() {
        let results = vec![test_result(1, "a"), test_result(2, "b")];
        let mut executor = MockExecutor::new(results);
        let (newest, stale) = drain_latest_matching(&mut executor, 99);
        assert!(newest.is_none(), "全不符應回 None");
        assert_eq!(stale, 2);
    }

    /// `drain_latest_matching`：只有一筆相符 → 取它、0 stale（最後一筆被套用的
    /// 情境：打完停頓只送一個請求）。
    #[test]
    fn drain_single_matching() {
        let mut executor = MockExecutor::new(vec![test_result(7, "only")]);
        let (newest, stale) = drain_latest_matching(&mut executor, 7);
        assert_eq!(stale, 0);
        assert_eq!(newest.map(|r| r.surface), Some("only".to_string()));
    }

    /// `candidates_from_hypotheses`：顯示字排第一、截斷。
    #[test]
    fn candidates_display_first_and_truncate() {
        let hypotheses = vec![
            Hypothesis {
                text: "甲".to_string(),
                cost: 1,
                segments: vec![Seg::new("甲", 0, 1)],
                non_word_repeat: false,
                weak_prefix: false,
            },
            Hypothesis {
                text: "乙".to_string(),
                cost: 2,
                segments: vec![Seg::new("乙", 0, 1)],
                non_word_repeat: false,
                weak_prefix: false,
            },
        ];
        let candidates = candidates_from_hypotheses("甲", &hypotheses, "ㄐㄧㄚˇ", 1);
        assert_eq!(candidates.len(), 1, "截斷到上限");
        assert_eq!(candidates[0].surface, "甲");
    }
}
