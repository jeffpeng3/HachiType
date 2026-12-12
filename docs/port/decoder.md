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
| holdout 231 | 74.0%（CER 4.22%） | 75.3%（CER 4.07%，改對 3／改壞 0，McNemar p=0.25） |

模型修好了但效應很小、holdout 不顯著。**`zh-select-scan` 的校準表不可信**：它用自己的
`choose_gated` 重現，候選集與計分和產品路徑不同（tune 2／2 給 84.5%，產品只有 81.3%；
holdout 給 p=0.0117，產品 p=0.25），高估約 6 倍。校準一律以 `ht-cli bench` 為準。
結論：`weight = 2.0`／`margin = 2.0` **不達改預設條件**（產品 holdout p=0.25），
**預設維持 `0.5`／`3.0`**。

## 5. 相關文檔

- `docs/port/testing.md`「視窗解碼與 stateless n-best 的既知分歧（已由
  settle 重解修正）」：3 題的歷史釘住記錄與回退依據。
- `docs/port/engine.md`：引擎 Request／Idle 的總覽。