# 解碼器：視窗解碼、settle 整句重解與 epoch

注音路徑有兩層解碼：**逐鍵的視窗解碼**（打字中，低延遲）與 **settle 整句
重解**（停頓／下一鍵之前，整句上下文）。兩層共用同一份詞典、ctx、LM 與
`Decoder` 構造；差異只在解碼範圍。日文路的即時重解（`ht-core/src/ja/live.rs`）
用同一套 epoch／stale／預算機制，本文末有對照。

## 1. 視窗解碼（打字中）

`rebuild_zh_inner`（`crates/ht-core/src/engine/zh_candidates.rs`）每鍵只重解
尾巴 `ZH_WINDOW_SYLLABLES = 4` 音節＋左上下文 `ZH_WINDOW_CONTEXT = 2` 音節的
視窗；視窗外的前綴片段釘住沿用上一次結果（`window_locks` 鎖成
`segmentation`），`stitch_segments` 把前綴、視窗、後綴接回。這是
`28c7d61`（2026-11-30，「注音長句只重解尾巴視窗」）的延遲最佳化。

代價：到／道、鍵／件這類同音選擇在看不見整句的視窗裡決定；一旦釘住，
後續按鍵不會用更多上下文重解它。句長 > 6 音節時分歧只可能在長句出現。
`docs/port/testing.md`「視窗解碼與 stateless n-best」記錄了評測分歧
（`dev/user-reported/120`、`dev/homophones/56`；`dev/homophones/57` 是注音
lane 被 `go`／ㄕㄟ 的原型詞碰撞重置，已於 2026-12-12 修正）。

**不要**調大 `ZH_WINDOW_SYLLABLES` 或關掉視窗：那等於逐鍵整句解碼，全部
長句的打字延遲一起回退。

## 2. settle 整句重解（zh-settle，2026-12-12）

`crates/ht-core/src/session/zh_settle.rs`。打字中維持視窗解碼；**settle
（停頓 ≥ `idle_threshold`）**與**下一鍵之前**把「最後一個 user unit 之後」
的範圍用整句 bigram 上下文重解一次（`redecode_full`：`Lattice::build` ＋
`Decoder::nbest`，與 `ht-cli bench` 的 stateless 路徑同參數），結果直接
套用成 composition（`apply_settle_result`）。

### 觸發時機

- `Session::press` 入口：`zh_settle_apply_pending()` 先把上一個完成的結果
  套用（在 `bump_epoch()` 之前，結果的 epoch 才對得上），再 `bump_epoch()`、
  `zh_settle_note_input()`。
- 引擎 `Request::Idle`（`crates/ht-engine/src/lib.rs`）：`zh_settle_idle()`
  判定已停頓就建請求送執行緒，`zh_settle_apply_pending()` 收結果。
- **commit 路徑永不觸發重解**；commit 的是已套用的 composition。

### 範圍與 owner 規則

重解範圍＝最後一個 user unit 之後；前綴（user units＋已 commit）逐字節
不動。結果的 segments 一律 `Auto` owner，**絕不**產生 user unit、**絕不**
喂 learning（`SettleRequest.learning = false`，且 `hint` 不進
`redecode_full`）。

### epoch 與 stale（§5）

`Session.epoch` 每鍵 +1（`press_key` 入口，不論走哪條分支）。
`SettleRequest` 帶建請求時的 `epoch`；`apply_settle_result` 檢查
`result.epoch != self.epoch` → 丟棄並計 `stale_discards`。背景執行緒永遠
只能提交與「建請求那一刻」同 epoch 的結果；其後的任何輸入都讓它過期。

### 預算與自適應 cap（`ZhSettleConfig`／`AdaptiveCap`）

| 參數 | 值 | 說明 |
|---|---|---|
| `budget` | 200ms | 超過記 `timed_out`；`duration > request.budget` |
| `cap` 起始 | 64 | 一次送多少音節 |
| `cap` 下限／上限 | 16／96 | 自適應的邊界 |
| 降 cap | 逾時連續 2 次 | `cap = max(16, floor(n × 0.8))` |
| 升 cap | `n == cap` 且 <100ms 連續 3 次 | `cap = min(96, cap + 4)` |
| 探測 | `cap < n ≤ cap + 3` 仍送；`n > cap + 3` 跳過（計 `skipped_long`） | `should_send` |
| merge | 100ms | **見下「合併的實作現況」**——100ms 時間窗目前無獨立計時實作 |
| queue | 1 running ＋ 1 queued | 新輸入直接覆蓋 queued（只留最新） |

兩個方向都要**連續**門檻次才動（hysteresis），單一事件不抖。

### 合併的實作現況（100ms merge）

規格列了「合併間隔 100ms」。**現版本沒有獨立的 100ms 計時合併**；請求的合併由
**「1 running ＋ 1 queued、新輸入丟掉 queued」＋ `apply_pending` 的 drain** 自然完成：

- worker 忙時，新請求**覆蓋**舊 queued → 同一時間只留最新請求。
- `zh_settle_apply_pending` 把已完成結果收完、**取最新且 epoch 相符者套用**，
  epoch 不符的丟棄計 `stale_discards`；較舊但相符的結果被最新者取代（不套用）。

因此「同一時間窗內只保留最新請求」這個**效果**已達成（靠佇列覆蓋＋drain，不靠
100ms 計時器）。`ZhSettleConfig.merge` 欄位保留給日后做真正的獨立時間窗合併
（例如 worker 空閒時也抑制 100ms 內的重複請求），現版本未用它計時。

### 防護（任一成立 → 不送／不套用）

`zh_settle_guards_pass`：候選視窗開著、游標在中間編輯（`zh_cell()` 不在
尾巴）、有待套用 commit、不在注音 lane、`pending` 非空（有未完成按鍵）、
有字面或字面尾巴、有待套用補全或快照。這些狀態下直接套用會蓋掉使用者
正在做的事，全部跳過。

### 統計（debug 可見，`Session::zh_settle_stats()`）

`requests`、`stale_discards`、`timed_out`、`applied`、`applied_changed`、
`applied_changed_misfire`（套用後顯示與套用前相同＝白做）、`skipped_long`、
`cap`。

### 逃生口

**預設啟用**（`ZhSettleConfig::default()` 的 `enabled=true`）；只有環境變數
明確設 `off` 才關。

- 主名：`HT_SETTLE_REDECODE=off` → `zh_settle.enabled=false`，整條路徑關閉，
  行為回到 main（視窗解碼）。關閉時 `zh_settle_stats()` 回 `None`。
- 舊名（早期文件筆誤，少一個 E）：`HT_SETTLE_RECODE=off` 也接受，但**新名
  優先**：`HT_SETTLE_REDECODE` 有設就只看它，沒設才看 `HT_SETTLE_RECODE`。
  程式碼位置：`crates/ht-engine/src/config.rs`。

### 測試／CI 參數

`ZhSettleConfig::test_fixed()`：固定 cap 64、`adaptive = false`、
`synchronous = true`（測試用 `SyncExecutor`，`flush()` 同步算完回結果）、
`budget = 3600s`（**不靠真實時間**；debug 建置的解碼會超過 200ms，測試
若用 200ms 預算會隨機 `timed_out`）。`SessionConfig.zh_settle` 預設是
`ZhSettleConfig::default()`（production：執行緒、200ms、自適應）。

## 3. 與 ja live 的對照

`crates/ht-core/src/ja/live.rs` 的日文即時重解用同一組抽象：

| | ja live | zh settle |
|---|---|---|
| 觸發 | 每鍵（非同步，游標在尾巴時） | settle 停頓／下一鍵之前 |
| 範圍 | 整句（日文句子短） | 最後一個 user unit 之後 |
| 過期判定 | epoch 不符 → 丟棄 | 同一套（`stale_discards`） |
| 預算 | 有預算、逾時降級 | 200ms＋自適應 cap |
| 套用時機 | 按鍵前套用已完成結果 | 同一個位置（`press_key` 入口） |

差異：ja 的句子天然短、逐鍵重解負擔得起；注音長句逐鍵整句解碼會回退
延遲，所以注音用「視窗解碼打底＋settle 整句重解修正」的兩層設計。

## 4. zh-select 重排的現況、前文與 gating（2026-12-12，預設全關）

注音候選的神經重排在 `crates/ht-core/src/zh/select.rs`：統計 n-best 的最後一步
`Decoder::rerank_select`（`crates/ht-core/src/decode/nbest.rs`）呼叫 `rerank_nbest`，
模型缺席、音節數不在 `min..=max_syllables`、或合法候選不在 `2..=max_candidates`
時原樣保留統計排序。

既有設定（`SelectConfig::default()`）：`weight = 0.5`、`margin = 3.0`；前文固定空
字串；重排範圍是**全部**詞表內的候選（最多 `max_candidates`，目前 16）。合法候選
超過上限就整筆放棄，所以 `ht-cli bench --top 32` 下模型幾乎不跑（實測 1151 題
只有 2 題）。

本分支加的是**預設關閉**的可選參數（不改預設，行為與改動前逐位元相同）：

| 參數 | 預設 | 意義 |
|---|---|---|
| `SelectOptions::context_chars` | 0 | 送進模型的已 commit 前文字數；0＝不送 |
| `SelectOptions::gate_top` | 0 | 只讓前幾名參與重排；0＝全部 |
| `SessionConfig::select_context_chars` | 0 | 同上，走 Session 路徑 |
| `SessionConfig::select_gate_top` | 0 | 同上 |

前文的取值是 `Session::committed`（已 commit 的左文，**不含**目前組字）：
`ZhAssembly::committed` 給視窗解碼，`SettleRequest::left` 給 settle 重解；截尾用
`context_tail`（與學習提示的尾端同一種定義）。評測旗標：`ht-cli bench
--select-model on --select-context N --select-gate N --latency`。

量測（1151 題、寬鬆、`--top 32`，2026-12-12）：A（現況）／B（前文 8）／
C（top-3 gating）／D（前文＋gating）四組的 top1／top5／top10／oracle／OOV／CER
**完全相同**（79.4%／95.7%／96.9%／98.3%／1.7%／3.47%），`--split holdout` 也
相同；`--cases` 的 SHA 四組一致。模型分數確實隨前文變（同一題前文不同、分數不同），
但融合後沒有任何候選超過 `margin = 3.0`，所以排序不動。延遲見
`/tmp/opencode/select-context-result.md`。結論：**不改預設**。

### 2026-12-13「0 次覆寫」矛盾的診斷與修正

上一輪（`weight=100`、`margin=0`、gate=3、tune 920）看到「913 次推論、0 次覆寫」，
但 probe 直接呼叫 `SelectModel::score` 時候選分數確實不同。兩個原因：

1. **模型檔**：當時用 `/tmp` 的量化副本；資料根的 `model.q8_0.gguf` 缺 `ht.quant`
   metadata、`QuantZhSelect::load` 拒載。用 repo 自己的工具重量化即修復
   （`candle-zh-check --convert --quant q8_0 --model-dir <目錄>`，`HT_ZH_SELECT_WEIGHTS`
   指向它）。**不改資料根。**
2. **抵銷 bug（真正核心）**：`rerank_nbest` 當時在 `Decoder::nbest` 內部呼叫，而
   `nbest` 之後每個呼叫端都又依成本重排——`ZhConverter::nbest_with_stats_context`
   的 `rank_candidates`、引擎 `rank_zh_hypotheses`（個人學習＋`apply_rerank`）、
   settle 的 `rank_for_redecode`。提升被這些 cost 重排抵銷，模型等於沒開，所以
   「分數有差、融合卻永遠不改排序」。修正：`rerank_nbest` 移出 `nbest`，改成獨立的
   `Decoder::rerank_select`，由呼叫端在**所有**其他重排之後當最後一步呼叫。

修正後產品路徑（`ht-cli bench`）量測（寬鬆、gate=3）：

| | off（純統計） | on（0.5／3.0） |
|---|---|---|
| tune 920 | 80.8% | 81.3%（＋5） |
| holdout 231（舊切分） | 74.0%（CER 4.22%） | 75.3%（CER 4.07%，改對 3／改壞 0，McNemar p=0.25） |

（上表 holdout 是 2026-12-14 splitmix64 重切前的舊切分，且已用於調參
觀察，不是盲測；新切分數字待完整評測根重跑，BLOCKED。）
模型修好了但效應很小、holdout 不顯著。**`zh-select-scan` 的校準表不可信**：它用自己的
`choose_gated` 重現，候選集與計分和產品路徑不同（tune 2／2 給 84.5%，產品只有 81.3%；
holdout 給 p=0.0117，產品 p=0.25），高估約 6 倍。校準一律以 `ht-cli bench` 為準。
結論：`weight = 2.0`／`margin = 2.0` **不達改預設條件**（產品 holdout p=0.25），
**預設維持 `0.5`／`3.0`**。

## 5. frontier 剪枝準則（2026-12-13 量測：鬱症 case 與兩個保留方向）

注音解碼有兩個 frontier，**兩者的排序都只看累計成本，沒有 lookahead、
沒有 heuristic 欄位**：

### 5.1 實際準則

**nbest 路徑**（產品逐鍵 `rebuild_zh_inner`、settle `redecode_full`、
`ht-cli bench` 都走這裡；`crates/ht-core/src/decode/nbest.rs`）：

- 狀態：`states[pos]` 是「（前詞詞面, 詞性碼）→ 路徑列表」。
- 展開數：`frontier_keys` 以每個 key 的最佳路徑 `(cost, len, 穩定鍵)`
  排序，取前 `beam` 個 key。有 bigram 時 `beam = DEFAULT_BEAM = 8`
  （`zh_decoder`、`redecode_full`、`ZhConverter` 三處設定）；`beam = 0`
  時以 `max(k, 1)` 為上限。
- 每 key 的路徑數：中間層 `CONTEXT_PATHS = 2`（淺層，k < 24）或
  `CONTEXT_PATHS_DEEP = 8`（深層：有 bigram 且 k ≥ 24）；最後一層 = `k`。
- 成本：`scorer.edge_cost` ＝ 詞成本（含 unigram）＋ bigram 內插差額
  ＋ 詞性連接成本；另有非詞疊字的 `repeat_penalty`。
- 剪枝發生在每個位置的展開前：**只按累計成本排序，不看未來**。

**forward／best 路徑**（候選窗的 fallback 顯示、`cand_pool` 變體；
`crates/ht-core/src/decode/mod.rs`）：

- `put_best`：每個（前詞, 詞性）只留成本最低的一條路徑。
- `frontier`：`(cost, len, 穩定鍵)` 排序取前 `beam`（0＝不限）。
- 同樣沒有 lookahead。

### 5.2 鬱症 case 的完整追蹤

`dev/user-reported/116`，讀音 `ㄩˋ ㄓㄥˋ ㄏㄞˊ ㄍㄨˋ ㄧˋ ㄓㄜˋ ㄧㄤˋ
ㄍㄠˇ ㄖㄣˊ`，正解「鬱症還故意這樣搞人」。

- **模型下的真 optimum**（`forward()`、beam=0）：正解，cost 45242。
- **預設 beam=8**：正解不在 top-32；top-1 是「育症還故意這樣搞人」
  （47948）。
- **beam 掃描**：beam ≤ 18 正解皆缺席；**beam=19 是最小修好寬度**
  （rank 1，45242）。與先前「beam=19 才修好、80 音節 p95 8.5→17.9ms」
  的判斷一致。

兩個剪枝點（重現 `nbest` loop 追蹤；血緣與排名與實際 `Decoder::nbest`
一致，差異只在 32 候選深層平分的穩定鍵排序）：

1. **pos=1 的 key 級 beam**：ㄩˋ 在 pos=1 有 210 個候選 key。鬱的累計
   成本 13193（詞成本 11989 ＋ (1−μ) 內插懲罰 1204）排 **#19**；前 8
   名是玉 10493、愈 10606、欲 10866、育 10997、裕 11608、預 11668、
   域 11711、與 11754。beam=8 在 #8 切斷，**鬱不展開**。被誰取代：
   前 8 名；最終贏家是 #4 的育（育症還…，47948）。
2. **pos=3 的每 key 路徑數上限**：鬱症**詞條**邊（0→2，21767）與
   裕政、豫政同分，重現追蹤裡以 #8 撐過 pos=2 的 frontier；但接
   「還」後總成本 29571 在 key (還,0) 下排第 9——8 個槽位全被更便宜
   的 len=3 路徑（育症還 24308、育正還 24401…育政還 26799）佔住，
   `CONTEXT_PATHS = 8` 上限把它剪掉（29571 > 26799，與平分排序無關）。

**beam=19 為什麼修得好**：鬱被展開後，[鬱,症] ＝ 14779——鬱→症 的
bigram 強（這一步 1586，比 育→症 的 6488 便宜 4902），比 育症 17485
還便宜；[鬱,症,還] ＝ 21602 成為 (還,0) 下最便宜，整句以
**鬱|症|還|故意|這樣|搞|人**（7 段）完成，cost 45242。注意：勝出路徑
的分詞是單字「鬱」「症」，**鬱症這個詞條本身從未勝出**——詞條成本
21767 比 鬱+症 單字組合 14779 貴，強 bigram 只存在於 LM，不存在於
詞條成本。

### 5.3 兩個「保留更多 frontier」方向的量測（程式已刪，數字留存）

兩個方向都曾用暫態的 `Decoder` 欄位實作並量測：`frontier_lb`（下方
估計）與 `frontier_tail`（分層保留，含 `Scorer::bigram_potential` 與
`min_syllable_cost()`）。量測結論是兩個都不該進產品路徑，**程式已全數
刪除**（本 repo 規則：死欄位、永遠不跑的 if 直接刪，見 `AGENTS.md`
「專案相容性原則」）；這兩個參數在產品路徑完全不可達（無 env、無
CLI、呼叫端不設），留著只是熱路徑上永遠 false 的 if。完整實作與量測
程式在 commit `2c4ba8c`（`git show 2c4ba8c`），重測時抄回、量完再刪。

**(a) `frontier_lb`——admissible 下方估計**

- 量測實作：frontier 分數加 `(n − pos) × 詞格單音節邊最小詞成本`
  （`frontier()` 與 `frontier_keys()`）。
- **可證明是 no-op**：同一個位置的邊集與剩餘音節數對所有狀態相同，
  這個項是同一個常數，不改變排序、不改變剪枝。實測 `--cases` 輸出與
  預設**逐位元組相同**（SHA-256 `0c8c1010…`，1151 題全部相同），
  延遲相同（80 音節 p95 8.65 vs 8.76ms，雜訊範圍）。
- 更強的理由：**「保證不剪掉最優路徑」的下方估計必須是精確的後綴
  最優成本**（＝向後完整 DP＝不需要剪枝）；任何依賴前詞的「下界」
  都必須用實際 bigram 機率（bi 可以是 0，不是下界）。**在這個架構
  裡，admissible 與 useful 互斥。**

**(b) `frontier_tail`——依 bigram 潛力分層保留**

- 量測實作：主分數（累計成本）的 top-`beam` 之外，從接下來
  `4 × tail` 個 key 裡，按 bigram 內插機率 `μ·P_bi + (1−μ)·P_uni`
  的最大值再留 `tail` 個。
- **鬱症 case：tail=3 是最小修好值**（掃描窗 12 涵蓋鬱的 #19；
  tail=2 的窗 8 不夠）。修好後 rank 1，cost 45242。
- **1151 題**（`ht-cli bench --top 32`；`--cases` SHA：預設與 lb
  `0c8c1010…`、tail3 `2e8e54bc…`、tail4 `419ae594…`、
  tail8 `1ff027f1…`、tail16 `a22a9269…`）：

  | 設定 | top1 | top5 | top10 | oracle@32 | OOV | CER | 80 音節 p95 |
  |---|---:|---:|---:|---:|---:|---:|---:|
  | 預設 | 79.4% | 95.7% | 96.9% | 98.3% | 1.7% | 3.47% | 8.76ms |
  | `frontier_lb` | 79.4% | 95.7% | 96.9% | 98.3% | 1.7% | 3.47% | 8.65ms |
  | `frontier_tail=3` | 79.5% | 95.8% | 97.0% | 98.5% | 1.5% | 3.42% | 12.80ms（**+46%**） |
  | `frontier_tail=4` | 79.5% | 95.8% | 97.1% | 98.6% | 1.4% | 3.42% | 12.87ms（+47%） |
  | `frontier_tail=8` | 79.5% | 95.8% | 97.0% | 98.6% | 1.4% | 3.42% | 19.25ms（+120%） |
  | `frontier_tail=16` | 79.5% | 95.8% | 97.0% | 98.6% | 1.4% | 3.42% | 22.81ms（+160%） |

  tail=3／4／8／16 對基準都是同一組數字：改對 1（鬱症）、改壞 0，
  McNemar p=1.0000，Δtop1 95% 區間 [0, 3] 列、ΔCER [−0.12, 0.00]
  百分點——**不顯著**。其餘 3 個 top-1 改變全是「本來就錯、還是
  錯」：`dev/user-reported/1`、`dev/oov/1`、`probe/s2r-probe/55`
  的 鏡/淨 同音，正解「拭鏡布」排名 13→17、8→9、8→9（被 拭淨布
  卡住）。
- **延遲**（release，逐鍵 `Session::press` 的 CPU time，與
  `zh_long_latency` 同計時法；20 音節 p95）：

  | 設定 | 80 音節 p50 | 80 音節 p95 | 20 音節 p95 |
  |---|---:|---:|---:|
  | 預設 | 25.9µs | 8.76ms | 7.17ms |
  | `frontier_lb` | 25.2µs | 8.65ms | 7.34ms |
  | `frontier_tail=3` | 26.3µs | 12.80ms（**+46%**） | 10.19ms（+42%） |
  | `frontier_tail=4` | 25.5µs | 12.87ms（+47%） | 11.17ms（+56%） |
  | `frontier_tail=8` | 29.5µs | 19.25ms（+120%） | 15.56ms（+117%） |
  | `frontier_tail=16` | 26.0µs | 22.81ms（+160%） | 20.78ms（+190%） |

### 5.4 結論：不改預設、程式刪除

驗收線是「修好 case 且 p95 沒有可觀惡化（< +20%）」：`frontier_tail=3`
修好 case，但 80 音節 p95 **+46%**——超過預算兩倍多。**維持
`DEFAULT_BEAM = 8`，兩個方向都不進產品路徑。**

不改的原因：

1. 收益只有 1 題（p=1.0，不顯著），而且引入 鏡/淨 三案的新錯誤方向。
2. 最小修好配置的逐鍵成本 +46%；逐鍵熱路徑每鍵都付 bigram 掃描。
3. 根因不是「beam 太窄」，是「排序函數沒有 lookahead」：加寬 beam 或
   分層保留都是補丁，真正的修復點在成本模型或排序（下節）。
4. 兩個參數在產品路徑不可達（無 env、無 CLI、呼叫端不設），留著就是
   死碼——依「專案相容性原則」直接刪，結論與量測數字留在本節。

### 5.5 未來若要做該怎麼做

1. **可做的下一步——修成本模型而不是修搜尋**：鬱症的詞條成本 21767
   比 鬱+症 單字組合 14779 貴——強 bigram 只在 LM、不在詞條成本。
   搜尋不用動、延遲不用付。這是四個方向裡唯一不需要付逐鍵成本的。
   **2026-12-13 已驗證成本組成並量掉一個修法，見 §5.7。**
2. **把放寬放在 settle，不放在逐鍵**：settle 整句重解是離線窗口
   （200ms 預算＋自適應 cap），逐鍵路徑維持 beam=8。只放寬
   `redecode_full` 的 beam 不影響打字延遲；要量的是 settle 的
   `timed_out` 與 `applied_changed`。
3. **詞級後綴下界取代位置級下界**：`suffix_table()` 已經算「從 `at`
   到結尾的最佳成本」（詞性級）。延伸到（前詞, 詞性）級並拿來排
   frontier，就是 A* 的精確 heuristic——可加、不剪最優路徑，代價是
   一次向後 DP（解碼約 2 倍）。5.3(a) 的位置級下界已證明無效，只有
   這個詞級精確版有作用。
4. **分層保留若要做**：掃描窗改自適應（例如只掃到第 `2×beam` 個
   key、且只有第 beam 與 beam+1 名的分差小於門檻時才掃），並把逐鍵
   與 settle 分開量；在拿出「p95 < +20% 且收益顯著」的量測之前，
   不要進產品路徑。

### 5.6 量測方法（可重現）

- 1151 題：`ht-cli bench --root <評測根> --top 32
  --cases <file> --rowstats <file>`；配對統計用
  `scripts/eval/stats.py compare <基準> <新> --label <…>`。
- 分層保留與 env 開關：**需要暫態接回，不用留程式**。完整實作在
  commit `2c4ba8c`（`git show 2c4ba8c`：`Decoder` 的 `frontier_lb`／
  `frontier_tail` 欄位、`frontier()`／`frontier_keys()` 的分層邏輯、
  `Scorer::bigram_potential`、三處暫態 env 開關
  `HT_FRONTIER_LB`／`HT_FRONTIER_TAIL`——`ZhConverter::nbest_with_stats`、
  `zh_decoder`、`redecode_full`）。重測：抄回→量→還原，產品分支保持
  沒有這些符號。
- 延遲：80／20 音節逐鍵 `Session::press` 的 CPU time
  （`ht_testdata::cpu`，與 `zh_long_latency` 同構），release；或暫時
  把 `zh_decoder`／`redecode_full` 接上同一組 env 開關後跑
  `cargo test --release -p ht-core --test zh_long_latency`。
- 鬱症追蹤：beam 掃描 {0, 4, 8, …, 1024} ＋ `nbest` loop 重現（重現
  與實際輸出的差異只在 32 候選平分的穩定鍵排序，血緣與排名一致）。

### 5.7 cost-double：詞條成本組成的實測與「字級鏈定價」變體（2026-12-13，程式已刪）

**成本組成（release 診斷，build-zh＋build-zh-bigram；數值與 §5.2 一致）：**

| 詞條路徑 `鬱症`（句首） | 值 | 來源 |
|---|---:|---|
| prw（P(ㄩˋ ㄓㄥˋ\|鬱症)，tier=2） | 0.011725 | lexicon.bin |
| pcost(prw) | 4446 | `ht-engine/src/loader.rs` 的 `pcost(prw)+pcost(uni)` |
| lm.uni(鬱症)（偽計數） | 1.0e-7 | `ht-data/src/zh/lm.rs` |
| pcost(uni) | 16118 | 同上 |
| length_bonus（2 音節） | −1 | `ht-core/src/score.rs` `ScoreContext::word_cost` |
| LmScorer delta（無詞級 bigram，只剩 (1−μ) 懲罰） | +1204 | `score.rs` `LmScorer::word_cost`／`delta` |
| **邊總成本** | **21767** | |

| 單字路徑 | Edge::cost | arc 成本 |
|---|---:|---:|
| 鬱（pcost(6.2e-6)＋(1−μ) 懲罰 1204） | 11989 | 13193 |
| 症（pcost(5.2e-5)；delta(鬱,症) = **−8278**） | 9863 | 1586 |
| **合計** | | **14779**（詞條貴 6988） |

**「重複計費」的實際樣貌（代數驗證）：** `loader.rs` 詞條成本的 `+pcost(lm.uni(word))`
與 `LmScorer::delta` 的 `−pcost(P_uni)` 是同一個數，**精確抵消**：邊總成本＝
`pcost(prw)＋pcost(詞級內插機率)＋length_bonus`（2 音節 −1；4446＋17322−1＝21767，
與表格一致）。所以「詞條邊不再加內插差額」與「詞條成本＝自身
成本＋與前詞 bigram」兩個提法對總成本都是 **no-op**（鬱症仍 21767）。真正的不對稱是：
單字路徑吃得掉 鬱→症 的 −8278 強 bigram；詞條路徑的 delta 只查（前詞, 詞面），
**字內 bigram 永遠查不到**，還多付偽計數 uni 的 16118＋prw 的 4446。

**量掉的變體（字級鏈定價）：** `ScoreContext::word_chain_cost`（預設關）＋暫態
`HT_WORD_CHAIN_COST`：2 字以上 Lexicon 詞面改按字級內插鏈
`Σ -ln(μ·P_bi(c_i|c_{i-1}) + (1−μ)·P_uni(c_i))` 定價，詞條自身成本不套用。
鬱症 21767→19224（仍輸 玉正 18160，**116 題未修好**：`rank: null`，top1
「鬱症還顧逸這樣搞人」66920）；代價是所有多字詞失去詞頻訊號：

| 設定 | top1 | top5 | oracle@32 | CER | holdout top1／CER | 80 音節 p50／p95 | 20 音節 p50 |
|---|---:|---:|---:|---:|---:|---:|---:|
| 預設 | 79.4% | 95.7% | 98.3% | 3.47% | 74.0%／4.22%（舊切分、非盲測） | 26.3µs／8.98ms | 21.0µs |
| chain | **20.8%** | 38.8% | 55.9% | **23.55%** | 19.9%／24.15% | 26.0µs／8.52ms | 20.8µs |

配對統計（1151 題）：改對 12、**改壞 687**，McNemar p=0.0000，Δtop1 95% 區間
[−710, −640] 列、ΔCER [19.06, 21.09] 百分點。`--cases` SHA：預設 `0c8c1010…`
（與 §5.3 基準相同）、chain `eb80e9e7…`。延遲無變化（chain 只多幾位數的逐字
LM 查詢）。80 音節輸出從正解變成「金天天氣很好我想去臺北車戰復進吃五餐順便買
一杯咖飛鳴天早上…」。

**判定：維持預設，程式全數刪除**（本輪自訂驗收線：top1 提升且 CER 不惡化、
0 題變壞；這裡 687 題變壞，遠超任何可接受範圍）。chain 定價把詞頻訊號從每個多字詞抽掉，
代價遠大於收益；「詞條比單字分解貴」的解法不能靠抽掉詞頻，只能靠**在保留詞頻
的前提下讓詞條吃到字內 bigram**（例如詞條成本＝min(詞級內插, 字級鏈)＋詞頻加權），
那需要新的校準實驗，不在本輪範圍。

## 6. 相關文檔

- `docs/port/testing.md`「視窗解碼與 stateless n-best 的既知分歧（已由
  settle 重解修正）」：3 題的歷史釘住記錄與回退依據。
- `docs/port/engine.md`：引擎 Request／Idle 的總覽。