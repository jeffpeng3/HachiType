# testing：內圈與 gate 都用 nextest，doctest 另外跑

gate 的標準指令是 `cargo nextest run --workspace` 加
`cargo test --workspace --doc`。nextest 負責單元與整合測試，doctest 它完全不跑，
必須獨立補上。兩步都失敗即紅。

內圈（agent 自己驗一個小改動）用 `scripts/test-plan.sh`，從 diff 挑受影響的
crate／模組，底層是 nextest，最後補 doctest。mbx 只快取編譯，不會幫忙挑測試，
所以這一層要自己選；**test 一律不走 mbx**，nextest 與 cargo test 都直接跑。

clippy／check 則統一走 `scripts/check.sh`：有 mbx 就用共用快取，沒有就退回
cargo，`HT_NO_MBX=1` 可強制走 cargo。範圍與 gc 政策見
[`docs/port/mbx.md`](mbx.md)。

## 兩層分工

| 場景 | 指令 | 範圍 |
|---|---|---|
| 內圈 | `scripts/test-plan.sh --run` | 只跑 diff 推出來的 crate／模組 |
| 內圈（直接跑全部） | `scripts/test.sh` | 全部 nextest 加 doctest |
| clippy／check | `scripts/check.sh` | 走 mbx 共用快取；`HT_NO_MBX=1` 退回 cargo |
| gate（Linux／CI） | `cargo nextest run --workspace` + `cargo test --workspace --doc` | 全部，不准選擇性跳過 |
| 相容性守門 | `scripts/check-nextest-compat.sh` | 同一份 workspace 上比對 nextest 與 `cargo test` |
| checker／gate 並行度 | `scripts/test-run.sh <core\|engine\|workspace>` | 槽位＋背壓，動態決定執行緒數（見下節） |

`test-plan.sh` 輸出的第一行就寫明「這不是 gate」。內圈指令通過不代表可以合併。
checker 與 CI 的 gate 都跑上面的 nextest 指令。

Windows 的 `windows (msvc)` job 已改用 `cargo nextest run --workspace` 加
`cargo test --workspace --doc`，與 Linux gate 相同（2026-11-30 切換，實際時間
由下一輪 CI 驗）。`test-windows` 仍跑 `cargo test --workspace`：它驗的是沒有
資料包也能編過、跑得動，另外涵蓋 i686 與 installer 的獨立 workspace，和資料
齊全的 gate 分工不同。

Linux 的測試 job 現在也切成 `--partition slice:1/2`／`slice:2/2` 兩個
平行 job，覆蓋驗證（兩邊相加等於完整清單、交集為空、沒有漏掉）只在 1/2 跑；
「真實資料測試真的跑過」改掃全量那一輪的輸出（`NEXTEST_LOG` ＋
`check-real-data-tests.sh --from-log`），不再重跑 119 支。partition 與清單的
語意（`slice` 是對篩選後的集合再切）見 [`docs/ci.md`](../ci.md)。

切 Windows nextest 時要注意 `ht-tsf` 的 host 測試：它們用
`host_test_lock::serial()` 序列化，但這把鎖是行程內的 `Mutex`，nextest 每個
測試一個 process，跨 process 不會互斥。若下一輪 CI 出現 ht-tsf host 測試
flaky，用 nextest 的 test group 把 `ht-tsf` 限成同時一支，而不是回頭用
`cargo test`。實測若仍超過 15 分鐘，再用
`cargo nextest run --workspace --partition count:N/idx:M` 切成 2～3 個 job。

## 動態並行度：`scripts/test-run.sh`（槽位＋背壓＋引擎令牌）

`AGENTS.md` 的 checker 並行度原本是寫死的 `NEXTEST_TEST_THREADS=8/3/6`，
現在改走 `scripts/test-run.sh`：`-j` 用 `max(1, 0.9 × cores)`，槽位限制同時跑
的重測試數量，跑之前對 `/proc/loadavg` 做一次背壓；同時活著的
`ht-engine` 子行程數另外由全域令牌池限制（見下節「引擎令牌池」）。

### 介面

```sh
scripts/test-run.sh core        # cargo nextest run -p ht-core
scripts/test-run.sh engine      # cargo nextest run -p ht-engine
scripts/test-run.sh workspace   # cargo nextest run --workspace
# 自訂參數原樣傳給 cargo nextest run：
scripts/test-run.sh -- -p ht-core -E 'test(/session::mixed/)'
```

### 槽位

- 槽位檔 `/tmp/opencode/test-slot.{0..N-1}.lock`，數目預設 4，
  `HT_TEST_SLOTS` 可覆寫。
- 非阻塞輪詢搶槽位：搶不到會印「等待槽位」與已等秒數，每 2 秒重試一輪；
  上限 `HT_TEST_WAIT` 秒（預設 600），逾時不跑，exit 1。
- 用 `flock`；沒有 `flock` 的環境（macOS）退回 `mkdir` 原子鎖，鎖目錄記
  pid，持有者已死視為殘鎖、清掉重試。
- 結束（含失敗、訊號中斷）釋放槽位。cargo 明確不繼承鎖的 fd
  （`9>&-`），避免殘留子行程扣著鎖。

### 背壓

跑之前讀 `/proc/loadavg`（非 Linux 跳過）：`load1 > cores × 1.2` → 等
5 秒再試，最多等 2 分鐘，之後照跑並印警告。只在起跑前做一次，跑期間不
動態調整（理由見下節）。

### 執行緒公式

```
threads         = max(1, 0.9 × cores)      # 單一 run 的執行緒上限，20 核 → 18
HT_TEST_TOKENS  = max(2, 1.5 × cores)      # 所有 run 共用的引擎總量，20 核 → 30
```

- `ht-engine` 的整合測試每支 spawn 一個引擎子行程，但同時引擎數由令牌池
  限制，不再靠把 `-j` 折半：一個被分到 2 threads 的 run 會變成長尾，改成
  資源層令牌後，測試結束令牌立刻釋放、等待中的測試馬上接手。
- `HT_TEST_THREADS` 直接覆寫執行緒數；`HT_TEST_TOKENS` 已設定時沿用，
  不覆寫。
- `CARGO_BUILD_JOBS` 一律 6：編譯並行與測試並行分開，避免多 agent 同時
  編譯時互相超車。
- 診斷訊息一律走 stderr，cargo 的輸出原樣轉發，格式不變。

### 引擎令牌池（`ht_testdata::token`）

`ht-engine` 的整合測試在 spawn 前呼叫 `ht_testdata::token::acquire_engine_token()`，
拿到的 `EngineToken` 跟著測試／handle 活到結束，drop 時釋放。

- 鎖檔 `<tmp>/opencode/ht-test-tokens`（`HT_TEST_TOKEN_FILE` 可覆寫），長度
  至少等於令牌數（只增不減，Rust 對 EOF 之後的 byte 一樣能加鎖）；每個令牌
  是檔案裡的一個 byte。
- 令牌數 `HT_TEST_TOKENS`，預設 `max(2, 1.5 × cores)`（20 核 → 30）；這是
  所有 run 共用的總量。單一 run 的執行緒另有 `0.9 × cores` 上限（20 核 →
  18），所以單 run 最多 18 顆引擎、兩個 run 並行才逼近 30 顆。
- Linux 優先 `F_OFD_SETLK`（鎖屬於 open file description），核心／檔案系統
  不支援時退回 `F_SETLK`；其他 unix 用 `F_SETLK`；Windows 用 `LockFileEx`；
  其他平台不限制，只求編譯。鎖檔每個程序只開一次（`OnceLock`），同程序
  兩個執行緒靠 `Mutex`＋已持有清單避免拿到同一個 byte。
- crash 安全：byte lock 由作業系統在行程結束時釋放（含 `kill -9`），
  不需要清理殘鎖，鎖檔本身可以重複使用。
- 沒有接令牌的 `ht-engine` spawn 等於繞過上限；新增子行程測試一律走
  `tests/support/engine.rs` 的 `spawn_engine`。
- 行為測試在 `crates/ht-testdata/tests/tokens.rs`：同程序兩個執行緒不得
  拿到同一個 byte；4 個子行程搶 2 個令牌時同時持有數不得超過 2。
- `HT_TEST_TOKEN_TRACE=<path>` 會把 acquire／release（含負責的引擎 pid、
  release 時引擎是否還活著）追加到檔案；量「同時引擎數」與查交接空窗用。

### 為什麼不用 load 動態縮 `-j`（會震盪）

回授迴路：load 升高 → 縮 `−j` → 吞吐下降 → load 回落 → 放大 `-j` →
load 又升高……在門檻附近反覆震盪。而且 `loadavg` 是過去 1 分鐘的平均，
落後的訊號，照它決策永遠慢半拍。所以改成「固定預算＋起跑前一次背壓」：
執行緒數在起跑時由 `max(1, 0.9 × cores)` 決定一次，load 太高就等；跑期間不
動態調整，沒有震盪。真正的資源上限放在令牌池：引擎數由 byte-range 鎖
決定，比用執行緒數猜引擎數準確得多。

### 環境變數

| 變數 | 預設 | 用途 |
|---|---|---|
| `HT_TEST_SLOTS` | 4 | 槽位數（同時跑的重測試數） |
| `HT_TEST_WAIT` | 600 | 等槽位上限秒數；逾時不跑，exit 1 |
| `HT_TEST_THREADS` | `max(1, 0.9 × cores)` | 覆寫執行緒數（單 run 上限） |
| `HT_TEST_TOKENS` | `max(2, 1.5 × cores)` | 所有 run 共用的同時引擎數；已設定則沿用 |
| `HT_TEST_TOKEN_FILE` | `<tmp>/opencode/ht-test-tokens` | 覆寫令牌鎖檔（測試隔離用） |

### 與 `test-plan.sh` 的分工

`test-plan.sh` 決定「跑什麼」（diff 影響的 crate／模組）；`test-run.sh`
決定「用多少並行度」（槽位、背壓、執行緒數）。內圈用 `test-plan.sh
--run`；checker／gate 的並行度走 `test-run.sh`。兩者互不取代。

## 缺資料與 golden gate

需要外部資料的測試用 `ht_testdata::require_data!`，行為依環境分兩段：

| 環境 | 缺測試資料 | 輸出 |
|---|---|---|
| 本機未設 `HT_REQUIRE_DATA` | 跳過該測試，不讓內圈紅 | stderr 印 `SKIP：缺少測試資料：…` |
| CI／`HT_REQUIRE_DATA=1` | 直接 panic，測試失敗 | `HT_REQUIRE_DATA=1，但缺少測試資料：…` |

`HT_REQUIRE_DATA` 空字串、`0`、`false` 都視同未設定；其他值都算開啟。手寫
`let Some(...) else` 的站點用 `ht_testdata::skip_missing!`，走同一套判定。
刻意允許缺席的開發者 fixture 用 `report_optional_missing`，不受嚴格模式影響。

CI 的 `linux` nextest 與 `test-compat` 都設 `HT_REQUIRE_DATA=1`，所以缺資料
不會被跳過。`linux` job 另外跑 `cargo run -q -p ht-cli -- eval zh-golden` 當
注音 golden gate：案例數必須是 43，且全部通過；未達 43/43 或案例數不是 43
時 `ht-cli` 以非零 exit 結束，CI 就紅。比對範圍：逐步全比（步數、preedit、
游標 rune、候選清單順序與內容）加 commit 串接。expected 是前身協定快照，
13 個案例因現行刻意行為漂移（候選模式游標停片段起點、候選混入 Mixed 解讀、
select 只高亮、Shift+符號直接送 `<`、前身折疊 handled=false 的步驟）已在
EVAL-2 重 bless 並逐案記理由（`testdata/golden/zh/README.md`）；
`revision`／`mode`／`handled` 仍是前身協定欄位不比。

注音 golden 與 mixed golden 已進版控，放在 repo 的 `testdata/golden/`。
`eval zh-golden` 未指定 `--testdata` 時優先讀這一份，不需要 `HT_TESTDATA`；
`--testdata` 仍可覆寫。`ht_testdata::golden_path` 先找 repo 的 `testdata/`，
沒有才退回外部資料根的 `ht-testdata/`。

43 題是**注音** golden，不要套到日文：日文 golden 是另一份
`crates/ht-core/tests/fixtures/ja-golden.json`，共 749 筆 = `modern_500` 500 筆 +
`hard_cases` 35 筆 + `ajimee_200` 200 筆 + `decode.rs` 固定讀音 14 筆。
兩份題庫的門檻與檔案都不同。

**規則：測試期望必須進版控，不得只存在資料包。** 會改變 golden 行為的
修改，要跟 `testdata/golden/` 的 `cases.json` 與 `expected/*.jsonl` 一起
commit；只重新上傳資料包不算完成。

### `candidate_golden` 的 oracle

`crates/ht-core/tests/candidate_golden.rs` 凍結 zh 候選組裝的行為（31 案：11 個
固定語料＋bopomola `daily.readings` 前 20 題）。fixture 從第 2 版起多一個
`oracle` 欄位，記「該案例的目標句在候選前 10 名／前 32 名」與名次：

```json
"oracle": { "rank": 3, "in_top10": true, "in_top32": true }
```

- 只有 bopomola 那 20 題有目標句；固定語料沒有，`oracle` 是 `null`（fixture 裡
  省略）。
- 比對是候選 `surface` 與目標句**逐位元組相等**，不受寬鬆對照影響：fixture 是
  行為快照，不依賴 BY-ND 的異體字表。準確率的 oracle 看 `ht-cli bench`，兩者
  不要混用。
- 排名用另一個 `max_candidates = 32` 的 session 重播同一串按鍵算出來，**不改變**
  快照記錄的 10 個候選與選字結果；改動只影響 `oracle` 欄位。
- CI 必須比滿 31 案。bopomola 那 20 題的輸入有兩條來源，兩條都不必把產生的
  讀音檔放進版控（`generated/*.readings` 是小麥注音詞庫衍生，見 `.gitignore`）：
  1. 讀音檔存在時照舊用它——先找 repo 內的
     `testdata/eval/bopomola/generated/daily.readings`（本機若產生在 repo 內），
     再退回 repo 上一層共用根的同名本機快取（`scripts/eval/prepare-root.sh`）。
  2. 兩者都沒有（CI：資料包不含 `eval/`）時，用 fixture 已記錄的 20 組按鍵序列
     當輸入，目標句取自 tracked 的 `testdata/eval/bopomola/sets/daily.txt`
     （CC0，與讀音檔同序）。fixture 的 `keys` 本來就是讀音檔推導出來的按鍵，
     所以 CI 一樣比滿 31 案，只有那 20 題的輸入來自 fixture；輸出（候選、選字、
     oracle）仍逐欄比對。
  `HT_CANDIDATE_GOLDEN_NO_READINGS=1` 強制走第 2 條，用來在有讀音檔的機器上驗
  CI 那條路徑。上面兩條都拿不到 20 題時（例如 fixture 壞了）才會少於 31 案：
  未設 `HT_REQUIRE_DATA` 時整支跳過、印 `SKIP：`，設了直接 panic。
- bless 一定要有讀音檔（`HT_BLESS=1` 配 `HT_CANDIDATE_GOLDEN_NO_READINGS=1` 會
  panic）：拿 fixture 自己的按鍵重生 fixture 是循環。bless 前也斷言湊滿 31 案，
  缺讀音不會寫出殘缺 fixture。
- 重新產生：`HT_BLESS=1 cargo nextest run -p ht-core --test candidate_golden`。
  `GOLDEN_VERSION` 是 2；格式再改就再 +1，舊 fixture 直接重 bless、不向後相容。
- 測試 `renaming_the_goal_candidate_flips_only_oracle` 把目標句的那個候選改名，
  驗 `oracle` 變 `false` 而其餘快照不變；`fixture_oracle_rank_and_thresholds_agree`
  核對 fixture 的 rank 與兩個門檻一致。輸入來源另外有三支：
  `readings_lookup_prefers_repo_copy`（repo 內優先、其次共用根、都沒有回 `None`）、
  `fixture_bopomola_cases_are_replayable`（fixture 按鍵逐字還原、目標句與
  `daily.txt` 同序）、`fixture_fallback_matches_readings_inputs`（有讀音檔時
  兩條來源的按鍵與目標句完全相同）。

### ST-6 之後未知詞邊要付連接成本（`keys_fuzz_golden` 的 +1 是刻意修正）

`crates/ht-core/src/lattice/lexicon.rs` 的 `UNKNOWN_POS` 原本是 `u16::MAX`，與
`score::BOS_POS` 同值；未知詞邊後面的邊因此被當成「句首之後」，連接成本表
查得到、算成 0。ST-6 把它改成 `u16::MAX - 1`，未知詞邊不再冒充 BOS，查表落空
就退回 `DEFAULT_CONNECTION_COST`（`score.rs`，值 1）。所以**每一條含未知詞邊
的路徑成本 +1**，含兩條就 +2。這是刻意的語意修正：未知詞不該有「句首」特權，
否則未知＋任意詞的組合會被系統性低估；代價是未知詞候選的絕對成本各加 1。

`keys_fuzz_golden` 凍結的是逐鍵行為加最後候選清單的 `surface`／`cost`，所以
這 1 點差會出現在快照裡。2026-12-15 重 bless 的 diff：10 個案例（`seq-026`、
`seq-039`、`seq-061`、`seq-067`、`seq-084`、`seq-104`、`seq-143`、`seq-245`、
`seq-258`、`seq-285`）、79 筆 `candidates[].cost`，全部只增不減，增量只有
+1（74 筆）與 +2（5 筆：`seq-067` 三筆、`seq-245` 兩筆，各是兩條未知詞邊）；
`seq-026` 的 `candidates[0]`（`親ㄍㄨㄞˊ警`）就是 51277 → 51278。
`surface`、候選順序、`steps`、`left`、`final_commit`、`status` 一格都沒動，
代表只改了計費、沒有改選字結果。

要確認「只有計費變」的方法：把 `UNKNOWN_POS` 暫時改回 `u16::MAX` 再
`HT_BLESS=1` 重跑，產出的 fixture 與重 bless 前**逐位元組相同**（實測 cmp 無
差異）。所以那 10 個案例的漂移全部來自 ST-6，不是資料根、也不是其他行為變更。

同一輪順手確認其他 golden 不受影響：`candidate_golden.json` 與
`ja_candidates_golden.json` 用 `HT_BLESS=1` 重跑後檔案不變（`git status` 只有
`keys_fuzz_golden.json` 有修改），`cargo run -q -p ht-cli -- eval zh-golden`
仍是 43/43；兩個候選 golden 比的是 `surface` 與順序，`eval zh-golden` 比的是
preedit／游標／候選文字／commit，都不看 `cost`。

重新產生：`HT_BLESS=1 cargo nextest run -p ht-core --test keys_fuzz_golden`
（會一併跑 `test_bless_writes_fixture`；只按 `-E 'test(keys_fuzz_golden)'` 不會
選到 bless 那個測試，要另外用 `-E 'test(test_bless_writes_fixture)'` 或
`--test keys_fuzz_golden` 全跑）。重 bless 前先把舊 fixture 另存，重 bless 後
逐案看 diff，確認只有預期的欄位變動；只把「成本全體平移」當成預期結果，出現
`surface` 或順序改變就代表是真的回歸，不能順手 bless 過去。

## host frontend trace（Linux 先紅）

`crates/ht-engine/src/host/` 是 engine 自己的 host frontend：TSF 只做
adapter，按鍵路由、gating、中英模式與呈現資料都在 engine 內（cutover 已
完成，`crates/ht-tsf/src/route.rs`、`chord.rs` 與 `service.rs` 的本地決策
已刪）。它的 trace 測試放在 repo 的 `testdata/host/traces/*.json`，每個檔案
是一串 host 事件加每一步的預期（決策、preedit、候選、highlight、commit）。

adapter 這一側的測試分兩層：`ht-tsf` 的 `session.rs` 測試在 Linux 跑；COM
回呼的測試（`service.rs` 的 `english_route_tests`、`imm32_order_tests`、
`focus_host_tests`、`privacy_host_tests`）只在 Windows 編，Linux 只做
`--target x86_64-pc-windows-msvc` 的型別檢查。

兩層共用同一個 **mock 引擎後端** `crates/ht-tsf/src/mock_backend.rs`
（`MockEngine` 記錄 `requests`、`MockBackend` 實作 `Transport`）。它只有兩件
事：**依序記下送出什麼請求**、**回測試排好的回應**——沒有任何路由／組字／
候選／隱私政策／學習的規則，所以不會和 `ht-engine::host` 漂移。測試用
`MockEngine::reply(op, …)`／`reply_host_event(kind, …)` 排 `HostFrame`、
`Response::State`／`Committed`／`Error` 與重連、掛住、關線等傳輸故障，再斷言
adapter 送了哪些請求（`sent`／`requests` 的 op 與欄位、順序）以及依回應做了
什麼宿主動作（吃掉／交還、commit 文字寫進文件、組字與候選畫面、CUAS 結果字串
與重排順序）。真正的決策仍以 `ht-engine` 的 route／`host_trace`／
`host_adapter_e2e` 測試為準。

排回應時用**事件種類**（`script_probe`／`script_key`／`script_key_up`／
`script_toggle`／`script_focus`）而不是「下一個 host 事件」：adapter 在每一輪
的第一鍵會先送焦點觀察（`focus`），用不分種類的排法會讓焦點觀察吃掉排給按鍵
的回應。若某個請求忘了排回應，adapter 走 fail-open（`{"ok":true}` 沒有 frame
就交還宿主），測試因此變紅而不是悄悄通過。

只改 `ht-tsf` 時，Linux 這一半可以照常 `scripts/test-plan.sh --run`；Windows
那一半只能靠 CI 的 `windows-msvc`／`test-windows` job，回報要寫明哪些只是
型別檢查。

使用者實機回報 bug 時，先加一個 trace 讓它在 Linux 變紅，再改引擎：

```sh
export HT_TESTDATA="$(git rev-parse --path-format=absolute --git-common-dir)/../../hachitype-data"
cargo nextest run -p ht-engine --test host_trace
HT_HOST_TRACE_VERBOSE=1 cargo nextest run -p ht-engine --test host_trace --success-output immediate
```

`HT_HOST_TRACE_VERBOSE=1` 會把每一步的實際值印出來，寫新案例時不必猜。格式
與用法見 `ht_engine::host::trace` 的模組文件。需要真實詞庫的案例照既有慣例走
`report_missing`，不另外發明跳過機制。

### Linux 端到端 host/adapter e2e（真 `ht-tsf::session::Session` ＋ 真 `ht-engine`）

`crates/ht-engine/tests/host_adapter_e2e.rs` 把 adapter 這一側也接進 Linux：

- `ht-tsf::session::Session`（Linux 可編的 IPC client／狀態機）送出 `host` op。
- 測試的 `WireTransport` 把請求**序列化成 JSON 文字**再反序列化成
  `ht_proto::Request`，交給真的 `Engine::handle`（真資料
  `load_engine_data` → `session_config(Mode::Mixed)`），回應以同樣的 JSON
  wire 回到 `Session::decode_reply`。沒有繞過 `Request::Host`／
  `Response::Host`，每則回應都先過 `Response::validate`。
- `Adapter` 模擬 TSF 的三個回呼（`OnTestKeyDown` → `OnKeyDown` → `OnKeyUp`）：
  Probe → 依 `HostFrame.action` 決定吃掉或交還；`commit_first` 時先送同一個
  `Key` commit 再交還（`pre_sent`，`OnKeyDown` 不再送第二次）；焦點、Idle、
  Toggle、CompositionTerminated、候選點選（帶 frame 的 `revision`／id）都走
  `Session::host`。它維護虛擬文件（committed text）、preedit 與候選窗，
  逐步斷言；`requests()`／`host_event_kinds()` 看 wire 上真的送了哪些事件。
- `engine_restart()` 換一顆新引擎模擬引擎重啟：adapter 重連握手、補
  `health`、英文時補 `Toggle`、重播 `host_log` 的組字。`engine_down()` 模擬
  斷線：按鍵 fail-open 交還宿主，不送 Key、不清畫面。
- 同一批 `testdata/host/traces/*.json` 也整套走真 wire 跑一遍
  （`existing_trace_cases_pass_through_the_real_wire`），所以那份 trace 檔的
  精神在兩層都守著：`host_trace` 守 `HostSession` 的決策，這裡守「adapter
  狀態機＋wire 之後決策仍相同」。

跑法（單一案例用 nextest filter）：

```sh
export HT_TESTDATA="$(git rev-parse --path-format=absolute --git-common-dir)/../../hachitype-data"
cargo nextest run -p ht-engine --test host_adapter_e2e
cargo nextest run -p ht-engine --test host_adapter_e2e -E 'test(page_down)'
```

新增案例：

1. 純引擎決策（`HostFrame` 內容）先加 `testdata/host/traces/*.json`；那份
   trace 會自動在這支 e2e 被重放。
2. 牽涉 adapter 流程（Probe/Key/KeyUp/commit_first/pre_sent、候選窗開關與
   `revision`、Toggle、Focus/Private/Blocked、Idle、重連與 `host_log` 重播）
   就在 `host_adapter_e2e.rs` 加成一個 `#[test]`：用 `Adapter::new()`（需要
   學習斷言時 `Adapter::with_learning(true)`）、`press(HostKey::…)`、
   `type_str("ji3")`、`toggle()`／`focus()`／`select(id)`／`engine_restart()`
   操作，斷言 `doc`／`preedit`／`window` 與 `host_event_kinds()`。
3. 需要 `HT_TESTDATA` 的新測試照本檔慣例：`if !require_data() { return; }`
   （走 `report_missing`）。

這支測試證明的是「Linux 可編的 client＋wire＋engine 核心」；Windows 的
COM／候選窗繪製／named pipe 與 `On*` 回呼本身仍只能在 Windows 或 CI 的
`--target x86_64-pc-windows-msvc` 型別檢查驗證，不能把這裡當成實機畫面已驗。

## 視窗解碼與 stateless n-best 的既知分歧（已由 settle 重解修正）

`ht-cli bench`（stateless）與 `ht-cli replay`（引擎實際路徑）在 1151 題
評測中曾有 3 題 top-1 不同。這 3 題的分歧已由 **settle 整句重解**（zh-settle，
2026-12-12）修正；測試 `crates/ht-engine/tests/known_stateless_vs_session_divergence.rs`
現在驗「兩條路徑一致」（開啟＋同步 flush 時 Session `preedit` 等於 stateless
top1）。以下的機制分析與釘住記錄保留作為歷史與回退依據。

### 機制：視窗解碼 vs 整句解碼

兩條路徑共用同一份詞典、LM 與解碼器構造（`Decoder::new`＋`LmScorer`、
`beam = DEFAULT_BEAM`），差異只在解碼範圍：

- **stateless**：`ZhConverter::nbest`（`crates/ht-cli/src/converter.rs`）把整句
  音節一次丟進 `Lattice::build`＋`Decoder::nbest`，整句 bigram 上下文。
- **Session**：`rebuild_zh_inner`（`crates/ht-core/src/engine/zh_candidates.rs`）
  每鍵只重解「尾巴 `ZH_WINDOW_SYLLABLES=4` 音節＋左上下文
  `ZH_WINDOW_CONTEXT=2` 音節」的視窗；視窗外的前綴片段釘住沿用上一次結果
  （`window_locks` 鎖成 `segmentation`），`stitch_segments` 把前綴、視窗、後綴
  接回。這是 `28c7d61`（2026-11-30，「注音長句只重解尾巴視窗」）的延遲最佳化。

到/道、鍵/件 這類同音選擇在看不見整句的視窗裡決定；一旦釘住，後續按鍵不會用
更多上下文重解它，整句解碼的正確答案反轉不了。句長 > 6 音節時視窗小於整句，
分歧只可能在長句出現。

### 釘住的 3 題

| id | 讀音 | 正解（stateless top1） | Session 顯示（釘住值） |
|---|---|---|---|
| dev/user-reported/120 | ㄕㄨㄛ ㄕˋ ㄊㄚ ㄗㄨㄛˋ ㄉㄜ˙ ㄧ ㄐㄧㄢˋ ㄅㄨˋ ㄕㄨˇ ㄐㄧㄠˇ ㄅㄣˇ | 說是他做的一鍵部署腳本 | 說是他做的一件部署腳本 |
| dev/homophones/56 | ㄨㄛˇ ㄨㄣˋ ㄉㄠˋ ㄌㄜ˙ ㄗㄨㄟˋ ㄒㄧㄣ ㄉㄜ˙ ㄒㄧㄠ ㄒㄧˊ | 我問到了最新的消息 | 我問道了最新的消息 |
| dev/homophones/57 | ㄌㄠˇ ㄕ ㄨㄣˋ ㄉㄠˋ ㄕㄟˊ ㄓ ㄉㄠˋ ㄉㄚˊ ㄢˋ | 老師問道誰知道答案 | 老師問到誰知道答案 |

57 的 Session 顯示不是視窗解碼分歧，而是無聲調音節（ㄕ）延伸成 `ㄕㄟ` 時，
按鍵 `go` 撞到英文原型詞而使整個注音 lane 交回混打（`syllables` 清空）；
2026-12-12 修正後，視窗解碼本身就等於正解，三題都改由 Session 層驗證。

測試各驗兩件事：(a) stateless n-best top1＝正解（整句解碼是對的）；(b) Session
的 `preedit()`＝釘住值（與正解不同是預期）。用 `HT_TESTDATA` 的資料根，缺資料
依「缺資料與 golden gate」的 pattern 跳過；zh-select 模型關閉（與 `replay`／
`bench` 同，釘住值不依賴模型檔）。

釘住值基於 lm `ed41faf9`（2026-12-12）。歷史：視窗機制早於 v0.4.0；最舊的
attic LM（`1beed99d`，pre-BC13）下這 3 題不分歧，BC13_max12 LM 重建（`13cf78a`）
之後才出現；藝|店 排除（`ed41faf9`）沒有改變這 3 題。資料輪或視窗參數改動讓
這 3 題翻轉時，先重跑診斷（整句 vs 視窗、逐音節追蹤）確認是資料還是行為變更，
再動期望值。

### 影響面

- 1151 題的 top1_ok 差異恰好這 3 題（0.26%）。照 top-1 字串比則有 5 題：多
  `probe/s2r-probe/23`、`moedict/55`，那 2 題兩條路徑都錯、錯法不同，不影響
  top1% 計數。
- `picks_per100`：3 題各貢獻 1 次 picks（3／Σ336）；全對時 3.50 → 3.47
  （−0.03）。
- stateless 是評測路徑，使用者看到的一直是 Session 路徑。Session 輸出仍是合法
  解碼（一件／問道／問到都是真實詞），代價是整句上下文下的最佳解。

### 已由 settle 重解修正（zh-settle，2026-12-12）

這 3 題的分歧已由 **settle 整句重解**（`crates/ht-core/src/session/zh_settle.rs`）
修正：打字中維持視窗解碼（低延遲）；**settle（停頓）**與**下一鍵之前**把最後
一個 user unit 之後的範圍用整句 bigram 上下文重解一次，結果全是 `Auto` owner、
不進 learning、commit 路徑永不套用。開啟＋同步 flush 後，`preedit()` 等於
stateless `nbest`（3 題都對）。`known_stateless_vs_session_divergence.rs` 已從
「釘住分歧」改成驗「兩條路徑一致」：核心解碼層（`redecode_full`）對 3 題都等於
正解；Session 層（`type_reading`＋`zh_settle_flush()`）對 3 題都驗 `preedit`
等於正解（57 的注音 lane 修正後，關閉 settle 的視窗結果也已等於正解）。

**但窗與整句在未套用時仍可能不同**：打字中（未停頓、未 flush）顯示仍是視窗
解碼結果；只有 settle／下一鍵之前才套用整句重解。`canary_without_redecode_*`
驗證關閉（`HT_SETTLE_REDECODE=off` 或 `enabled=false`）時 `preedit` 回到視窗
結果（與正解不同），證明非同步重解真的有作用。

設計、參數（預算 200ms、cap 64/16/96、±4、降 2 升 3、探測 +3、Δ=0、100ms
合併、1 running＋1 queued）、防護與自適應 cap 見 `docs/port/decoder.md`
「注音 settle 整句重解」一節。**不要**調大 `ZH_WINDOW_SYLLABLES` 或關掉視窗：
那等於逐鍵整句解碼，全部長句的打字延遲一起回退。

## 用法

```sh
# 預設跟 main 的 merge-base 比，含未 commit 的變更與未追蹤檔案
scripts/test-plan.sh

# 指定 base
scripts/test-plan.sh --base origin/main

# 直接給檔案清單，不讀 git（測試與 CI 除錯用）
scripts/test-plan.sh --files crates/ht-core/src/session/mixed.rs

# 位置參數也可以
scripts/test-plan.sh crates/ht-core/src/session/mixed.rs

# 真的執行建議指令；不加 --run 只印不跑
scripts/test-plan.sh --run

# 不挑檔案，直接跑內圈全套（nextest＋doctest）
scripts/test.sh

# 只跑單一 crate 或模組；參數原樣傳給 nextest
scripts/test.sh -p ht-core -E 'test(/session::mixed/)'
```

`cargo`、`cargo nextest`、`mbx` 都直接在 PATH 上，指令不需要再包一層。
`~/.local/bin/cargo` 目前是 mbx 的 shim；test 子命令會直接通過，要確定走
真正的 cargo 時用 `$HOME/.cargo/bin/cargo`（或 `$CARGO`）。clippy／check
走 `scripts/check.sh` 才用得到 mbx 快取。

輸出範例：

```
建議指令（nextest 跑單元＋整合，cargo test --doc 補 doctest）：
  cargo nextest run -p ht-engine
  cargo nextest run -p ht-core -E 'test(/session::mixed/)'
  cargo nextest run -p ht-core -E 'test(/session::input_style/)'
  cargo nextest run -p ht-core --test attested_cost
  cargo test -p ht-core --doc
  cargo test -p ht-engine --doc
```

## 延遲量測

完整句輸入延遲的入口是 `crates/ht-engine/benches/input_latency.rs`：

```sh
HT_TESTDATA=<資料根> \
  cargo bench -p ht-engine --bench input_latency
```

它走引擎的真實路徑：`load_engine_data` → `session_config(Mode::Mixed)` → 逐鍵
`Session::press`，另外量 `choose_candidate` 與 `Enter` commit，含首句冷快取、
逐字選字與同長度 ASCII baseline。日文前綴另跑 A 正常、B 拼不出詞、B2 無詞前綴、
C 外來語人名、D 混打五組，印出轉換次數與 `neural_requests`。資料包不在時整組跳過。

`bench` profile 繼承 `release`。只有 release／bench 的數字有意義；debug 建置的
延遲不能拿來比較，也不該寫進文件。要改樣本數用 `HT_BENCH_REPEATS`（預設 50）
與 `HT_BENCH_SELECT_REPEATS`（預設 10）；日文前綴用 `HT_BENCH_JA_REPEATS`
（預設 25），只跑日文可用 `HT_BENCH_JA_ONLY=1`。

### 預算測試量 CPU time

所有「量執行時間並斷言」的測試（`ht-core` 的 `tone7`、`long_run_latency`、
`long_run_mixed_latency`、`zh_long_latency`，以及 session 模組的
`test_ja_live_per_key_cost_budget`）用 `ht_testdata::cpu` 量**執行緒
CPU time**：unix 走 `clock_gettime(CLOCK_THREAD_CPUTIME_ID)`，Windows 走
`GetThreadTimes`，其他平台退回 wall-clock 只求編譯。wall-clock 仍記錄並印出，
但不當門檻；斷言失敗時兩個數字都在訊息裡，方便分辨「真的算太久」與「只是被
排隊」。helper 另提供 `ht_testdata::cpu::process`（`getrusage`／`GetProcessTimes`）
給跨執行緒的量測，目前沒有測試用到。

規則：

- 共用 helper 只有 `crates/ht-testdata/src/cpu.rs` 一份；測試檔不要自建私有
  `cpu_time` 模組。
- CPU time 看不到「阻塞型」退化：`thread::sleep` 或同步 IO 不耗 CPU 卻會凍結
  UI。`session::tests::test_ja_live_per_key_cost_budget` 因此另留一張
  wall-clock 阻塞網：同一鍵序跑 3 輪、逐鍵取 **min**，min < 100 ms 才過。
  排程噪音是暫時的，min 濾得掉；真阻塞每輪都會出現。這張網不是延遲門檻
  （延遲門檻仍是 CPU time），不要把 min 改回單輪 max——單輪 max 在平行負載
  下會偽失敗（2026-12 紅過三次）。時間斷言同樣只在 release 生效。
- 新的延遲斷言一律量 CPU time；門檻重標定法：每個測試跑 5 次，記 CPU time
  的 p50／p99／max，預算 = max(max × 1.5, 原預算)。
- 1ms 的絕對斷言（`long_run_scenarios_stay_within_budget`、
  `short_and_very_long_compositions_stay_flat`）依 2026-12-08 裁決 B 兩段式：
  **1ms 是目標，超過只印警告；5ms 是回歸門檻，超過才失敗**。實測 248 字
  情境最後一鍵 CPU 1.32–3.69ms（長 literal run 後音節轉換的真實計算成本，
  非排程噪音）；Phase 4 把 select 搬離按鍵執行緒後再收緊到目標值。相對
  斷言（3x、2x、p50 成長）維持相對語意，不改成絕對值。時間斷言只在
  release 生效，debug gate 不受影響。
- 時間斷言只在 release 生效的測試，debug 建置只驗正確性；驗收數字以 release
  為準。已確認的現況（2026-12-14）：`long_run_mixed_latency`、
  `zh_long_latency` 與 `long_run_latency` 的 200 鍵預算以
  `#[cfg(not(debug_assertions))]` 限 release；例外是 debug 也斷言的寬鬆
  預算——`long_run_latency` 1600 鍵 debug 50ms（release 5ms）、`tone7`
  `KEY_BUDGET` 50ms（debug／release 相同）。這些寬鬆值是防災難性退化的
  網，不是延遲門檻；不要為了讓 debug 過而放寬 release 預算。release
  延遲 CI job 屬 C 區，本文件只記錄現況、不新增 job。
- `ht-engine` 的 IPC／子行程測試（`hardening`、`socket`、`client`）量的是
  wall：round-trip 本質是 wall，這些測試不在 CPU time 遷移範圍。`prewarm`
  量程序 CPU time：release 門檻是載入 4s、預熱 2s，可用
  `HT_PREWARM_LOAD_SECS`／`HT_PREWARM_WARM_SECS` 覆寫；debug 不量載入成本
  （對產品沒有意義），只留 wall 卡死保險。正式驗收用 release。

## 對應規則

| 變更路徑 | 建議 |
|---|---|
| `crates/<name>/src/<file>.rs` | `nextest run -p <name> -E 'test(/<file>/)'` |
| `crates/<name>/src/<dir>/<file>.rs` | `nextest run -p <name> -E 'test(/<dir>::<file>/)'` |
| `crates/<name>/src/<dir>/mod.rs` | `nextest run -p <name> -E 'test(/<dir>/)'` |
| `crates/<name>/src/lib.rs`、`main.rs`、`src/bin/*` | `nextest run -p <name>`（整包） |
| `crates/<name>/tests/<test>.rs` | `nextest run -p <name> --test <test>` |
| `crates/<name>/tests/<test>/main.rs` | `nextest run -p <name> --test <test>` |
| `tests/<dir>/` 的其他檔案（共用 helper） | `nextest run -p <name>`（整包） |
| `Cargo.toml`、`Cargo.lock`、crate 根目錄 `build.rs` | `nextest run --workspace` |
| 任何受影響的 crate（有 lib target） | 最後補一行 `cargo test -p <name> --doc`；binary-only crate（沒有 lib target）不補，否則 cargo 會 exit 101 |
| `docs/`、`scripts/` | 不跑 Rust 測試 |
| `installer/` | 不跑 Rust 測試；另外提醒跑 `installer/validate-linux.sh` 與 `ht-tsf-smoke --json`（doctor） |
| 其他無法判斷的路徑、未追蹤的未知檔案 | `nextest run --workspace` + `cargo test --workspace --doc` |

`src/<dir>/build.rs` 是普通模組，不當成 build script。`src/` 底下非 `.rs` 的檔案
無法判斷影響範圍，直接跑 workspace。

## nextest 與 cargo test 的差異

- **每個測試獨立 process**。nextest 會為每個測試啟動新的 process，`static`、
  環境變數、panic hook、thread local 都不會跨測試共用。這比 libtest 的
  thread-per-test 隔離更強，但也表示依賴同一個 process 內共享狀態的測試會
  行為改變。目前 workspace 沒這種測試：`set_var` 只出現在 `ht-testdata`
  自己會還原環境變數的測試，以及 `ht-engine` 載入模型的正式程式碼；沒有
  `static mut`、沒有依賴 `--test-threads` 或測試順序。
- **不跑 doctest**。`nextest run` 只跑 lib／bin／integration target。doctest
  一定要另外跑 `cargo test --workspace --doc`。
- **`#[ignore]` 的統計名稱不同**。cargo test 算 `ignored`，nextest 算
  `skipped`。目前 workspace 的程式測試沒有 `#[ignore]`；唯一的 ignored 是
  `ht-testdata` 的 `require_data!` 文件範例（`crates/ht-testdata/src/lib.rs`
  第 44 行），本來就標成 `ignore`，保留不動。另有一個會執行的 doctest 在
  `ht-transport` 的 `pipe_name::name_from_sid`。
- **預設 fail-fast**。nextest 遇到第一個失敗會取消其餘測試；要完整統計用
  `--no-fail-fast`。失敗時 exit code 是 100，cargo test 是 101。兩者都會讓
  `set -e` 的腳本停下。
- **輸出格式不同**。nextest 會在失敗項目直接印測試全名、panic 位置、
  assertion 的 left／right 與 stdout／stderr 分段；定位資訊不比 cargo test 少。
- **過濾語法**。模組用 filterset：`-E 'test(/session::mixed/)'`；整合測試用
  `--test <name>`，和 cargo test 相同。

### 相容性實測（0.9.152，GB10，debug）

| 項目 | cargo test | nextest |
|---|---|---|
| 程式測試 passed | 1737 | 1737 |
| 程式測試 failed／ignored | 0／0 | 0／0（skipped 0） |
| doctest passed／ignored | 1／1 | 不跑，需另外補 |
| wall time | 550.95s | 86.67s |

同一份 `af822d5` 基準、同一台機器。nextest 快主要是把 68 個 target 的測試
排進同一批平行執行，不是少跑測試。doctest 另外跑一次約 25.6s（冷啟動）。

刻意讓一個測試失敗時，nextest 的輸出足以定位：

```
FAIL [   0.005s] (1/2) ht-core::__nextest_fail_probe fails_on_purpose
  thread 'fails_on_purpose' panicked at crates/ht-core/tests/__nextest_fail_probe.rs:10:5:
  assertion `left == right` failed: nextest failure output probe
    left: 4
   right: 5
```

## 版本釘選與相容性守門

本機用 `mise.toml` 釘住 `cargo-nextest = "0.9.152"`。CI 的
`NEXTEST_VERSION` 必須同版，linux job 會比對 `mise.toml` 與 workflow env，
不一致就紅。CI 用 `taiki-e/install-action` 安裝預編譯 binary，不從原始碼編。

每週一 03:00 UTC 的 `schedule` 會跑 `test-compat` job（也可以用
`workflow_dispatch` 手動觸發）。它先跑 nextest，再跑傳統
`cargo test --workspace --no-fail-fast`，比對 run／passed／failed／skipped
（cargo 的 ignored 對 nextest 的 skipped）與 exit code。數字分叉就紅，代表
nextest 漏跑、多跑或行為不同，不能只看兩邊都綠就放過。

平常 push／PR 的 gate 不跑 `test-compat`，只跑 nextest＋doctest；這支 job 是
長期漂移的守門，不是每次交件的負擔。

## 限制

- 模組過濾是對測試全名做 regex 子字串比對，只涵蓋名稱含該模組路徑的測試。
  整合測試不一定帶模組前綴；改 `src/` 不會自動跑 `tests/` 的每一支。
- 跨 crate 的間接影響（例如改 `ht-core` 的行為讓 `ht-engine` 測試失敗）抓不到。
  這種改動要自己加跑下游 crate，或直接跑 workspace。
- `--run` 只執行印出來的指令。延遲預算測試已改量 CPU time（見上文），和其他
  agent 同時跑重測試不會再讓時間斷言偽失敗，不需要為測試正確性排隊；
  `flock /tmp/opencode/cargo-test.lock` 自 2026-12-07 起不再是 gate 的一環。
  綁固定資源的測試用 per-process 唯一路徑（pid＋時間戳），不留需要序列化的
  測試。`prewarm` 的 release 門檻是 CPU time（可用環境變數調），debug 不量
  載入成本、wall 只當卡死保險；被平行負載拖慢時重跑即可。
- `test-windows` 仍用 `cargo test`；`windows (msvc)` gate 已切 nextest。

## 測試

```sh
bash -n scripts/test-plan.sh
bash -n scripts/test.sh
bash -n scripts/test-run.sh
bash -n scripts/check-nextest-compat.sh
scripts/test-plan-test.sh
```

`test-plan-test.sh` 只走 `--files` 與假 repo，不編譯、不執行測試；
`cargo metadata` 只查 target 清單，不編譯。
`check-nextest-compat.sh` 會真的跑兩套完整測試，平常不要放進內圈。
