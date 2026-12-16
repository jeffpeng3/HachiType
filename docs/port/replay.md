# replay：fixture、interactive repl 與 trace

`crates/ht-replay` 是**開發期**工具：把「使用者實際打的按鍵序列」寫成 fixture、
重播、比對 engine 輸出，也能互動式照著 wiki 打進去觀察引擎反應。它不在
installer／release 出貨清單：lib 跟著 workspace 編，CLI `ht-replay` 標
`required-features = ["dev"]`（`cargo build --release --workspace` 不建它）。

這裡不重做引擎決策：每個事件都是 `ht_proto::Request::Host`（真 protocol
JSON），決策與畫面全看引擎回的 `HostFrame`。engine e2e 不走 pipe；`ht-replay`
預設 spawn 真 `ht-engine` 子行程（stdio framing），也可以 `--in-process` 走
`Engine::handle`。

## 兩個東西，不要混在一起

| 工具 | 做什麼 | 不做什麼 |
|---|---|---|
| `scripts/fixture_editor.py` | 編輯／驗證 fixture JSON（list、增刪搬 step、改 expect、format、diff） | 不啟動引擎、不跑 replay |
| `crates/ht-replay`（`ht-replay` bin 與 lib） | 重播 fixture、比對預期、interactive repl、讀 trace | 不改 fixture 檔（除了 repl `:save` 新檔） |

## fixture 格式

`format` 是 `hachitype-replay-fixture`，`format_version` 是 `1`。權威定義在
`crates/ht-replay/src/fixture.rs`；v1 很嚴格：**不認識的欄位一律是錯誤**，
欄位要加就升版本。

```json
{
  "format": "hachitype-replay-fixture",
  "format_version": 1,
  "name": "zh-hachi",
  "description": "日文 lane：hachi 逐鍵組字、↓ 開候選窗、兩段式 Enter",
  "source": { "kind": "trace", "note": "testdata/host/traces/zh-hachi-ja.json" },
  "driver": "adapter",
  "settings": { "neural": false },
  "notes": ["補充說明"],
  "steps": [
    { "key": "h", "expect": { "route": "key", "action": "consume", "preedit": "ㄘ" } },
    { "key": "Down", "expect": { "navigating": true } },
    { "select": 2, "expect": { "selected_index": 2, "first_choice": "只", "selected": "子" } },
    { "event": { "kind": "idle" } },
    { "key_up": "ShiftLeft" }
  ],
  "expect_document": "8"
}
```

### metadata

| 欄位 | 說明 |
|---|---|
| `format`／`format_version` | 必填，見上 |
| `name` | 名稱；省略（或空字串）時 `run`／`run-all` 報表用 `unnamed`；`repl :save` 沒給 `--name` 時用輸出檔的檔名 |
| `description` | 這個案例守什麼 |
| `source` | `{ kind, url?, retrieved?, note? }`；`kind`：`manual`、`wiki`、`trace`、`recorder`、`corpus`、`repl` |
| `driver` | `adapter`（預設）或 `raw` |
| `settings` | 見下 |
| `notes` | 字串陣列 |
| `expect_document` | 跑完所有步驟後的完整虛擬文件文字 |

### settings

| 欄位 | 預設 | 子行程 | in-process |
|---|---|---|---|
| `neural` | 不指定（引擎預設 `auto`） | `--neural on\|off` | `config::Overrides { neural }` |
| `learning` | `false` | `settings.json` 的 `ja_learning` | 同一份 `settings.json` → `EffectiveSettings.learning` |
| `english` | `false` | steps 前先送一個 `Toggle` | 同 |
| `personal_seed` | 無（空白） | 複製進隔離的 `personal/` | 同 |
| `reset_personal` | 沒有 seed → `true`；有 seed → `false` | 握手後送 `ResetPersonal` | 同 |

兩邊後端讀**同一份** `settings.json`：`--personal-dir` 指向的隔離暫存目錄
（`<tmp>/ht-replay-<pid>-<n>-<tag>/`）裡寫一份固定設定（`ja_learning`、
`ja_conversion=live`、`toggle_key=right`、`start_mode=zhuyin`、`ctrl_punctuation`、
`zhuyin_error_hint`、`emoji_shortcut`、`selection_keys` 等；常數取自
`ht-settings`）。**不讀使用者的 `settings.json`、也不吃平台預設**：例如
`toggle_key` 在 Linux 預設是 `right`、Windows 是 `both`，不釘死就跨平台不
一致。case 目錄用完（後端 drop）就刪，不碰 repo 或使用者資料。

### steps

一個 step 恰好有 `key`／`key_up`／`probe`／`event`／`select` 其中一個，另可
帶 `note`、`expect` 與（repl `--record` 記的）`observed`。

| 欄位 | 說明 |
|---|---|
| `key` | 使用者按鍵 token（語法見下）；`adapter` driver 模擬完整按鍵流程 |
| `key_up` | 明確的放開事件 token（例如 `ShiftLeft`） |
| `probe` | 明確的 `Probe` 事件 token（不經 adapter 流程） |
| `event` | 原樣送出的 `HostEvent`（serde 形狀，`kind` 標籤），例如 `{"kind":"idle"}`、`{"kind":"focus","field":"blocked"}`、`{"kind":"key","text":"j","time_ms":12}` |
| `select` | 選第 `index` 個候選（0 起算）；driver 帶入目前畫面 revision 當 `id` |

### 按鍵 token

- 單一字元：`h`、`3`、`A`、`!`、`;`（空白寫 `Space`）。
- 具名鍵（不分大小寫）：`Enter`、`Escape`、`Backspace`、`Delete`、`Tab`、
  `BackTab`、`Left`、`Right`、`Up`、`Down`、`PageUp`、`PageDown`、`Home`、
  `End`、`Space`、`Convert`、`NonConvert`、`F1`–`F24`、`ShiftLeft`／
  `ShiftRight`、`Ctrl`、`Alt`、`Win`、`CapsLock`、`NumLock`、`ScrollLock`、`Kana`。
- 修飾鍵前綴：`Shift+`、`Ctrl+`、`Alt+`、`Win+`（順序不拘），例如
  `Shift+Enter`、`Ctrl+;`、`Ctrl+Shift+F11`。`Shift+a` 是 adapter 會看到的
  那一鍵：字面是大寫 `A`、`modifiers.shift = true`。非字母的 Shift 組合請直接
  寫產生的字元（`Shift+1` 實際是 `!`）——引擎收到的是「這一鍵打出什麼字」。
- 數字鍵盤：`KP7`、`KP0`、`KP.`（`source = keypad`）。
- `Caps` 狀態與 `time_ms`／`mouse` 不在 token 裡；要用就寫 raw `event`。

時間：**adapter driver 有假時鐘**（每個送出的按鍵事件 `time_ms` +20ms），不看
wall clock；單按 Shift 的時限判斷吃這個值。raw 事件保留 fixture 寫的
`time_ms`。ライブ変換／settle 用明確的 `idle` 事件，不 sleep。

### driver 模式

`adapter`（預設）模擬 TSF 的三個回呼，決策全部來自引擎回傳的 `HostFrame`：

1. `OnTestKeyDown` → `Probe`。`consume` 就吃掉；`pass` 且 `commit_first` 時先
   送同一個 `Key`（引擎的 Key 事件自己 commit 再 pass），再交還宿主。
2. `OnKeyDown` → `Key`。`consume` 吃掉；`pass` 交還宿主：虛擬文件自己把字面
   打進去（Enter 換行、Backspace 退一字）。
3. `OnKeyUp`：只有 Shift 的放開送引擎（單按切換中英）；其他鍵沿用
   `OnKeyDown` 的結果配對，不送。
4. 純修飾鍵（Ctrl／Alt／Win／Caps Lock 本身）不送 IPC。

`raw` 直接送 `HostEvent`（`key` → `Key`、`key_up` → `KeyUp`、`probe` → `Probe`、
`select` → `Select`），沒有 Probe 模擬、沒有 `commit_first`、host 型 pass 鍵
也不進虛擬文件。這是給「引擎到底回什麼 frame」用的逃生口。

觀察值是這一步**最後一則 frame** 的狀態：按一般鍵是 `Key` 的 frame；按 Shift
（token）時 `KeyUp` 才是最後一則，所以 `route` 是 `none`、`english` 已切換。

### expect

沒寫的欄位不檢查。`candidates` 完整比對；`candidates_contain` / `candidates_exclude` 順序不拘。

| 欄位 | 型別 | 說明 |
|---|---|---|
| `route` | string | `pass`、`key`、`literal`、`chord`、`convert`、`ctrl_punct`、`none` |
| `action` | string | `pass` 或 `consume` |
| `preedit` | string | 組字字串 |
| `candidates` | [string] | 候選清單（完整比對） |
| `candidates_contain` / `candidates_exclude` | [string] | 至少含／不得含 |
| `candidates_all_literal` | bool | 候選全部來自字面 |
| `highlighted` | int | 高亮索引 |
| `navigating` | bool | 候選選取模式 |
| `composing` | bool | 在組字 |
| `committed` | string | 這一步送出的文字；`""` 表示沒有送出 |
| `english` | bool | 中英模式 |
| `handled` | bool | 引擎是否處理了這一鍵 |
| `revision_unchanged` | bool | 畫面 revision 與上一步相同／不同 |
| `revision_increased` | bool | 畫面 revision 比上一步大／沒有 |
| `document` | string | 這一步之後的完整虛擬文件 |
| `selected_index` / `candidate_count` / `first_choice` / `selected` | int／string | `select` 步驟的選取紀錄（見下） |

`observed`（repl `--record`）是錄製當時的觀察值：`run` 會把它和現在比較，
不同時印一行 `note：observed（錄製時）與現在不同：…`，**不是**斷言。

### 選候選與「非首選」紀錄

`select` step 選指定索引（id＝索引，revision 由 driver 帶入）；driver 同時記下
`Selection { index, candidate_count, first_choice, selected }`，所以 fixture 可以
斷言「選到的不是首選」：

```json
{
  "select": 2,
  "observed": {
    "route": "none", "action": "consume", "preedit": "ㄓㄓ子",
    "composing": true, "handled": true, "revision": 6,
    "selection": { "index": 2, "candidate_count": 74, "first_choice": "只", "selected": "子" }
  },
  "expect": {
    "selected_index": 2, "candidate_count": 74,
    "first_choice": "只", "selected": "子"
  }
}
```

後續 corpus task 可以拿 `selection`（首選 vs 選到的候選）當非首選報告的資料
來源；格式已預留，這裡不做 URL→按鍵或 corpus 產生。

## 跑 fixture

```sh
# 內圈（dev-only bin，要 --features dev）
cargo run -p ht-replay --features dev --bin ht-replay -- run testdata/replay/zh-hachi.json
cargo run -p ht-replay --features dev --bin ht-replay -- run-all testdata/replay --quiet
cargo run -p ht-replay --features dev --bin ht-replay -- run-all testdata/replay --in-process
```

- `run <fixture>...`：逐個跑；每一步印出觀察值；任何 expectation 不符要指出
  **第幾步、預期／實際、這一步送出的請求**，exit 1。預期不符就停在該步（不跑
  後面的步驟、不檢查 `expect_document`）。
- `run-all <dir-or-fixture>...`：目錄展開成排序後的 `*.json`；其他同上。
- `validate <fixture>...`：只驗格式／token／expect 型別／`personal_seed`
  路徑，不開引擎。
- 選項：`--engine <path>`、`--data <dir>`（預設 `HT_TESTDATA` > `HT_DATA` >
  repo 兄弟目錄 `hachitype-data`）、`--in-process`、`--quiet`、`--verbose`。
- 引擎執行檔的尋找順序（`locate_engine`）：`--engine` → `HT_ENGINE_BIN` →
  目前執行檔往上 8 層的 `<dir>/ht-engine`（涵蓋 cargo 的
  `target/<profile>/deps/` 與本機 mbx 的
  `target/<profile>/build/<pkg>/<hash>/out/`）→ workspace 的
  `target/{debug,release}/ht-engine`（由 `CARGO_MANIFEST_DIR` 推 repo 根；
  `CARGO_TARGET_DIR` 有設就用它）。都找不到就回錯並說要建哪支。
- 子行程模式依啟動設定（`neural`／`learning`／`personal_seed`）**共用一顆
  常駐引擎**：每個 case 仍是 `Close`→`Hello` 新 session ＋`ResetPersonal`。
  debug build 的引擎載入真資料要幾十秒，`run-all` 每個檔重載會太慢。

### 兩個後端（子行程／in-process）

| | 子行程（預設） | `--in-process` |
|---|---|---|
| 傳輸 | 真 `ht-engine` 子行程、`ht_proto::write_message`／`read_message`（4-byte 長度前綴 JSON） | `ht_engine::loader::load_engine_data` ＋ `Engine::with_factory` ＋ `Engine::handle` |
| 設定 | `--data`、`--settings <tmp>/settings.json`、`--personal-dir <tmp>/personal`、`--neural on\|off` | 同一份 `settings.json` → `config::load`／`effective`／`session_config`、`Overrides.neural`，`Engine::set_settings` |
| 請求形狀 | 真 JSON 訊框 | 請求與回應仍做一次 JSON 序列化往返，再 `validate()` |
| 速度 | 引擎啟動＋資料載入（debug build 約 40 秒／顆） | 資料只載入一次，之後每個 case 換一個新 `Engine`（< 0.1s） |
| session | 每 case `Hello`→（`ResetPersonal`）→…→`Close` | 同 |

兩邊都先握手（`Hello`，`client = "ht-replay"`）、需要時送 `ResetPersonal`、收線
送 `Close`，回應一律 `Response::validate()`。fixture 行為應一致：
`crates/ht-replay/tests/engine_e2e.rs` 的
`the_real_engine_process_matches_in_process` 逐步比對兩個後端的觀察值。
引擎令牌（`ht_testdata::token`）在子行程模式照常取得，同時活著的引擎數不超過
`HT_TEST_TOKENS`。

## interactive repl

```sh
cargo run -p ht-replay --features dev --bin ht-replay -- repl
cargo run -p ht-replay --features dev --bin ht-replay -- repl --in-process --learning on --record
```

開一條真引擎連線（選項同 `run`：`--engine`、`--data`、`--in-process`），逐行讀
輸入、送一步、印 `preedit／candidates／highlighted／navigating／composing／
committed／document`（一行觀察值，同 `run` 的格式）。

輸入語法（一行一個 token）：

- 按鍵 token：`h`、`Enter`、`Down`、`ShiftRight`、`Shift+a`、`Ctrl+;`、`KP7`。
- 非按鍵：`idle`、`toggle`、`focus`、`blur`、`composition_terminated`、
  `composition_changed`、`key_up:ShiftLeft`、`probe:h`、`select:<index>`、
  `event:{"kind":"idle"}`。
- `:type <text>`：把文字逐字換成按鍵（`:type hachi` ＝ h、a、c、h、i；空白是
  `Space`）。中文／日文不能直接 `:type`，那是後續 corpus task。
- `:key <token>`：送任意按鍵 token（包括 `:key Escape`——單獨一行 `Esc`／
  `Escape` 是結束 repl）。
- `:raw <HostEvent JSON>`、`:select <index>`、`:doc`、`:state`、`:record on|off`。
- `:save <path>`：把目前的步驟存成 fixture（含 `driver`、`settings`、每步的
  token 與 `expect_document`；`--record` 開著時每步另記 `observed`）。
- `:quit`／`:q`、單獨一行 `Esc`／`Escape`、EOF：結束。

不 sleep：要 `Idle` 就打 `idle`。prompt `ht-replay> ` 會印到 stdout（給人看
的互動模式；非互動要報表就用 `run`）。

## trace 格式（未來 debug recorder）

`format` 是 `hachitype-replay-trace`，`format_version` 是 `1`。同樣支援兩種
檔案：

- **JSON**（單一物件，`events` 陣列）：

  ```json
  {
    "format": "hachitype-replay-trace",
    "format_version": 1,
    "name": "zh-ji3",
    "recorded_by": "ht-tsf debug recorder v1",
    "settings": { "learning": false },
    "events": [
      { "event": { "kind": "key", "text": "j" },
        "frame": { "route": "key", "action": "consume", "state": { "op": "state", "preedit": "ㄨ", "candidates": [], "cursor": 0 }, "revision": 1 } }
    ]
  }
  ```

- **JSONL**（debug recorder 直接 append；第一行是 header）：

  ```text
  {"kind":"header","format":"hachitype-replay-trace","format_version":1,"name":"zh-ji3","settings":{}}
  {"kind":"event","event":{"kind":"key","text":"j"},"frame":{...},"time_ms":12}
  ```

一則事件：

| 欄位 | 說明 |
|---|---|
| `event` | `HostEvent`（serde 形狀） |
| `frame` | 錄製當時引擎回的完整 `HostFrame`；重播時逐欄比對 |
| `expect` | 也可以只斷言部分欄位（同 fixture 的 `expect`，`selected_*` 除外） |
| `time_ms` | 錄製當時的宿主時間戳；只做紀錄，重播不看 |
| `note` | 備註 |

重播：`ht-replay trace <trace.json|jsonl>...`（選項同 `run`）。每個事件用 raw
driver 原樣送出（`HostEvent::Key` 等），`frame` 比對 route／action／preedit／
candidates／candidates_all_literal／highlighted／navigating／composing／
committed／english／handled／revision；不同就指出第幾則事件與欄位。`expect`
有值就再跑一次 `Expect` 斷言。settings 與 `expect_document` 同 fixture 慣例
（trace 沒有 `expect_document`）。

目前沒有 debug recorder 會產檔（那是下一條 task）；測試用手寫／程式錄的
trace（`crates/ht-replay/tests/engine_e2e.rs` 的
`a_trace_recorded_from_the_engine_replays_and_detects_a_changed_frame` 示範用
`EngineSession::host` 直接錄 frame → JSONL → 重播）。

## Python 編輯腳本

`scripts/fixture_editor.py`（stdlib、`uv run python`；只改 JSON，不開引擎）：

```sh
uv run python scripts/fixture_editor.py list testdata/replay/zh-hachi.json
uv run python scripts/fixture_editor.py show testdata/replay/zh-555-select.json --step 5
uv run python scripts/fixture_editor.py add f.json --key Enter --expect '{"committed":"8"}'
uv run python scripts/fixture_editor.py insert f.json --at 2 --key Down
uv run python scripts/fixture_editor.py delete f.json --at 3
uv run python scripts/fixture_editor.py move f.json --from 4 --to 0
uv run python scripts/fixture_editor.py expect f.json --at 4 --set preedit=8 --set navigating=true
uv run python scripts/fixture_editor.py document f.json --set 8
uv run python scripts/fixture_editor.py meta f.json --name x --source-kind wiki --source-url https://... --neural off
uv run python scripts/fixture_editor.py from-text f.json --text "hachi"
uv run python scripts/fixture_editor.py validate testdata/replay/*.json
uv run python scripts/fixture_editor.py format testdata/replay/*.json        # 原地重寫成穩定格式
uv run python scripts/fixture_editor.py format --check testdata/replay/*.json
uv run python scripts/fixture_editor.py diff a.json b.json                    # 摘要差異
```

- 索引（`--at`／`--from`／`--to`）是 0 起算的 step 索引。
- `add`／`insert` 的動作選項：`--key`、`--key-up`、`--probe`、`--event`、
  `--select`（剛好一個），可加 `--expect '<JSON>'`、`--note`。
- `expect`：`--set field=value`（型別照 expect 欄位：bool 要 `true`/`false`、
  int 要非負整數、list 用逗號分隔）、`--json '<JSON>'` 整個取代、`--clear`。
- `format` 的穩定格式與 Rust `Fixture::to_json()` **逐位元組相同**（鍵順序、
  省略預設值、2 空格縮排、非 ASCII 原樣）；repo 裡的 fixture 都要是那份格式
  （`engine_e2e.rs` 的 `repo_fixtures_are_in_the_stable_format` 與
  `test_fixture_editor.py` 都會檢查）。
- `from-text`：只支援 ASCII 可印字元與空白（空間 → `Space`）；非 ASCII 或 `+`
  明確報錯——文字→注音／讀音的轉換是後續 corpus task，不猜。
- `validate` 與 Rust `Fixture::validate` 規則一致（token 語法、expect 型別、
  `personal_seed` 路徑、step 恰好一個動作、未知欄位）。

## 從 wiki 重建（概念）

1. 在 wiki 上挑一段文字（含標點）；之後 corpus task 會做 URL → 字串 → 按鍵
   （中文注音、日文讀音、英文 ASCII、標點），產生 `source: {"kind":"wiki",
   "url":..., "retrieved":...}` 的 fixture 骨架。
2. 現在可以手動：用 `fixture_editor.py from-text` 起 ASCII 骨架，或用
   `ht-replay repl` 照著打、邊看引擎反應，`--record` + `:save` 留下 fixture。
3. 候選不是首選就在 `select` step 留下 `selection` 紀錄（`first_choice` vs
   `selected`）；corpus task 用它整理成報告，這裡只存。
4. 回歸：fixture 放 `testdata/replay/`（手寫）或 corpus task 指定的目錄，
   `ht-replay run-all` 跑，`fixture_editor.py format --check` 保持穩定格式。

## 不在這裡做的

- URL 抓取、文字→注音／讀音轉換、候選非首選 corpus 產生（下一條 task）。
- engine／TSF 的 debug recorder 實作（再下一條；格式、CLI 與 schema 已就緒）。
- 不改 protocol shape（讀既有 v8；`Hello` 的 `client` 只是字串）。
- 不在 `ht-engine`／`ht-tsf` 加行為變更或重複決策。

## 測試與跑法

- Rust 單元測試（parser、token、expect、trace 解析、repl 核心與 fake transport）
  在 `crates/ht-replay/src/*.rs`。
- `crates/ht-replay/tests/engine_e2e.rs`：真資料 + 真引擎。手寫 fixture 在
  `testdata/replay/`（`zh-hachi.json`、`zh-555-select.json`、
  `en-shift-toggle.json`）。缺資料走 `ht_testdata::report_missing`；
  `the_real_engine_process_matches_in_process` 需要 `ht-engine` 執行檔：
  **找不到就直接失敗**（訊息指出要 `cargo build -p ht-engine --bin ht-engine`
  或 `--engine`／`HT_ENGINE_BIN`），不會靜默跳過；只有明示
  `HT_REPLAY_SKIP_ENGINE_PROCESS=1` 才印一行 SKIP 並返回。`cargo nextest run
  --workspace` 會建 workspace 的 bin（本機 mbx 把測試執行檔放
  `target/<profile>/build/<pkg>/<hash>/out/`，`locate_engine` 往上找得到
  `target/<profile>/ht-engine`）。debug build 載入真資料約 40 秒（每個 test
  binary 一次；in-process 用 `OnceLock` 共用、子行程測試只開一顆引擎），所以
  整個 `engine_e2e` binary 約 80 秒（大頭是子行程引擎啟動）。
- fixture 的 JSON 編輯測試：`uv run python scripts/test_fixture_editor.py`
  （unittest，不碰引擎）。
- 內圈：`scripts/test-plan.sh --run`；gate／CI 照 `docs/port/testing.md`。

需要真資料的指令（本機）：

```sh
export HT_TESTDATA="$(git rev-parse --path-format=absolute --git-common-dir)/../../hachitype-data"
cargo nextest run -p ht-replay
cargo run -p ht-replay --features dev --bin ht-replay -- run-all testdata/replay
```

## 限制／已知取捨

- 子行程模式在 debug build 很慢（引擎啟動＋資料載入）；大量 fixture 用
  `--in-process` 或 release 建置的引擎（`--engine target/release/ht-engine`）。
- `ht-replay` 的 e2e 在 Linux 上驗；它不依賴 Windows 專屬程式碼，但 Windows 的
  真機 smoke 仍是使用者手動步驟。
- 候選清單來自真資料：資料（lexicon／模型）更新時，斷言完整清單或
  `candidate_count` 的 fixture 要跟著更新（`zh-555-select` 是刻意的例子）。
- observation 是「最後一則 frame」：adapter driver 的 Shift token 一次送
  Probe＋Key＋KeyUp，看到的是 KeyUp 之後的狀態。
- `adapter` driver 只模擬 TSF 的**按鍵路徑**（`OnTestKeyDown`／`OnKeyDown`／
  `OnKeyUp` 與 `HostFrame.action`／`commit_first`）。沒有模擬的 adapter 端
  行為：privacy 欄位判定本身（`ht-tsf` 的 `allowed()`／安全模式；引擎端的
  `FieldClass::Blocked` gating 仍可由 `{"kind":"focus","field":"blocked"}`
  事件測）、全域熱鍵、簡化字切換、IMM32 直通、候選窗 UI／caret／edit session
  ——那些留在 Windows 真機。
- `run` 在預期不符時停止該 case，不再檢查 `expect_document`。
- `observed` 只做顯示，不當斷言。
