# 錄製：debug build 的 engine／TSF debug recorder → `ht-replay` trace

使用者實機回報問題時，不必再靠描述或要 log：debug 建置的 engine 與 TSF 可以在
opt-in 之後把真實的 `HostEvent`／`HostFrame` 錄成 [`ht-replay`](replay.md) 讀得懂
的 trace，直接重播重現。**release 建置不含錄製程式碼**（兩邊都以
`cfg(debug_assertions)` 編譯），也不會預設寫任何檔。

| 錄製器 | 開關 | 建置條件 | 錄什麼 |
|---|---|---|---|
| engine | 環境變數 `HT_TRACE_PATH=<file>` | `cfg(debug_assertions)` | `Request::Host{event}` 與回應 `Response::Host{frame}` |
| TSF | 環境變數 `HT_TSF_TRACE_PATH=<file>` | `cfg(all(windows, debug_assertions))`（Linux 只在測試編 | adapter 送出／收到的 HostEvent／HostFrame ＋系統側旁註 |

兩個環境變數刻意分開（同一行程同時開兩個錄製器時寫不同檔）。**未設定（或空字串）
＝完全不開檔、不做任何事**；engine 端只在每個 `Request::Host` 多一次 bool 檢查。

驗證時用 debug 建置的兩個執行檔：

```sh
cargo build -p ht-engine --bin ht-engine
cargo build -p ht-replay --features dev --bin ht-replay
```

（`cargo build --release` 的 engine／DLL 沒有錄製碼，設了環境變數也只會被忽略。）

## Engine recorder（`HT_TRACE_PATH`）

- 位置：`crates/ht-engine/src/recorder.rs`；hook 在 `Engine::handle_with_token`
  的 `Request::Host` 分支（`Engine::note_host_event`）。
- 只錄真的進了 host frontend 的事件：`Response::Host { frame }` 才寫一則
  `event` 行（握手前被擋下的 `Response::Error` 不錄）。
- 一則事件行的欄位：`event`（`HostEvent` serde 形狀）、`frame`（完整
  `HostFrame`）、`time_ms`（從錄製器建立起的單調毫秒，只做紀錄）。涵蓋
  `Probe`、`Key`、`KeyUp`、`Focus`、`Select`、`Idle`、`Toggle`、
  `CompositionTerminated`、`CompositionChanged` 全部九種 host 事件。
- **不錄**：`Hello`／`ResetPersonal`／`Close`／`Health` 等非 Host 請求，舊
  `Request::Key`／`Literal`／`Idle`／`Toggle` op（HT 的 TSF 已不送；其他 wrapper
  走舊 op 就不會出現在 trace 裡），以及 `replay_into` 內部的重播事件。
- header：`format="hachitype-replay-trace"`、`format_version=1`、
  `name`=檔名去副檔名、`recorded_by="ht-engine debug recorder v1 (ht-engine
  <ver>, protocol 8)"`、`settings`（引擎生效設定的 `neural`／`learning`，沒有
  設定來源時是 `{}`）、`notes`（隱私與範圍提醒）。
- **多連線／多 session：一個 session 一個檔。** session id 是引擎行程內單調遞增
  （`Registry::next_session`，跨連線）。session 1 寫到 `HT_TRACE_PATH` 本身；
  session N ≥ 2 寫到 `<stem>-s<N><ext>`（`trace.jsonl` → `trace-s2.jsonl`）。
  同一 session 只屬於一條連線 worker thread，事件依 `Engine::handle` 順序寫入，
  所以**同一個 session 內的順序必然保留**；不同 session 不會交錯在同一個檔
  （交錯的事件流重播不回來）。socket／named pipe 模式的第二條連線、或同一條
  連線 `Close` 後重新 `Hello`，都會拿到新 session id → 新檔。
- 檔案在「這個 session 第一次錄到 Host 事件」時才以 `File::create` 建立（覆寫
  同名舊檔）並寫 header，之後每行寫完立刻 flush。沒有任何 Host 事件就沒有檔案
  （空 trace 不是合法的 trace）。
- **寫入失敗**（路徑不存在、磁碟錯誤…）：只 `log::warn!` 一次並停掉該 session
  的錄製；`Engine::handle` 照常回 `Response::Host`，輸入路徑不受影響。

## TSF recorder（`HT_TSF_TRACE_PATH`）

- 位置：`crates/ht-tsf/src/recorder.rs`（跨平台 writer＋thread-local 狀態）。
  `Session::host`（`crates/ht-tsf/src/session.rs`）是所有 adapter→engine HostEvent
  的唯一入口：送出的事件與收到的 `HostFrame` 都在那裡記一則 `kind: "event"`
  行（`Idle` 走非同步路徑，在 `idle_poll` 收到回應時補記）。Windows 的
  `service.rs` 在按鍵／焦點／點選／組字終止／hotkey／IMM32／CUAS 路徑附上系統側
  旁註。
- 只在 `cfg(all(windows, debug_assertions))` 編譯（Linux 測試也編，跑 writer
  單元測試）；`HT_TSF_TRACE_PATH` 未設定或空字串就停用。
- 錄製器是 **thread-local**：一個 TIP 的 UI 執行緒一份；第一次錄製時才建檔
  （覆寫同名舊檔）、寫 header，每行寫完立刻 flush。後續重新 Activate／引擎
  重連會接續同一個檔（見下方限制）。
- header：`recorded_by="ht-tsf debug recorder v1 (ht-tsf <ver>)"`、`settings={}`、
  `notes`（隱私與 extension 說明）。

### TSF trace 的 extension（與舊 v1 相容）

主體就是 v1 trace：每則 `HostEvent` 一行 `kind: "event"`，`event`＋`frame` 可以
直接 `ht-replay trace` 重播。系統側額外資訊放在**可選**欄位，舊 v1 trace 沒有
這些欄位照樣解析（`crates/ht-replay/src/trace.rs`）：

| 位置 | 欄位 | 內容 |
|---|---|---|
| event 行 | `system`（optional JSON object） | 產生這一則事件的系統側觀察 |
| 獨立一行 | `kind: "system"`, `system`（JSON object）, `time_ms`, `note` | 沒有對應 HostEvent 的旁註 |

重播器忽略兩者（不影響 `frame` 比對）；`Trace::parse` 讀 JSONL 時把 standalone
system 行收進 `Trace.system`，event 行的 `system` 留在 `TraceEvent.system`。
`to_jsonl` 重新輸出時把 standalone system 行放在事件之後（與事件的相對順序不
保證保留）。`Trace`／`TraceEvent` 都帶 `#[serde(default)]`，JSON 與 JSONL 兩種
形狀都相容。

### 系統側旁註的種類

放在 event 行的 `system`（`set_event_context`，附在下一則 HostEvent 上）：

- `raw_key`：`callback`（`OnTestKeyDown`／`OnKeyDown`／`OnKeyUp`…）、`vk`、
  `scan`、`text`（那一鍵產生的字元）、`named`、`modifiers`、`caps`、`repeat`、
  `keypad`、`time_ms`（`HostKey.time_ms`）、`field`（最近一次 `FocusObs` 的欄位
  類別）。
- `focus`：`field`（`normal`／`private`／`blocked`）、`secure`、`focused`（欄位
  類別，不含文字）。
- `candidate_select`：`revision`、`id`（候選窗點選）。
- `composition_terminated`：`by_cuas`／`by`（宿主終止或失焦收尾）。
- `hotkey`：`chord`、`action`、`vk`（全域快捷鍵送出的那一個 `Key`）。
- `commit_before_host`：`vk`、`scan`（Probe 之後先送 Key 的兩段式路徑）。
- `langbar_toggle`、`live_idle`：沒有額外欄位的來源標記。

獨立的 `kind: "system"` 行（`note_system`）：

- `blocked_key`：`callback`、`note: "blocked key withheld"`——**不含** vk／scan／
  文字（密碼欄／安全模式）。
- `adapter_action`：`callback`（`OnTestKeyDown`／`OnKeyDown`）、`vk`、`wants`／
  `commit_first`／`eaten`／`tested`（adapter 的吃掉／交還決策）。
- `present`：`composition_applied`、`candidate_window`、`composing`、
  `navigating`、`candidate_count`、`highlight`（組字／候選窗狀態變更摘要，不含
  文字）。
- `composition_terminated`（`by_cuas: true`）、`cuas_complete`（`by_cuas`、
  `reposted`、`vk`）、`imm32_passthrough`（`vk`、`scan`、`text`）、`hotkey`
  （`result: "blocked_secure"`／`"blocked_field"`）。

沒有錄的：候選窗繪製細節（位置／DPI／繪圖失敗）、`RegisterHotKey` 註冊本身、
TSF COM 生命週期（Activate／Deactivate 的內部狀態），以及任何沒有造成
HostEvent 的處理（例如 `OnTestKeyUp` 非 Shift 的 vk 配對）。`Immersive`／
安全模式欄位的按鍵內容一律不錄（見下）。

## 怎麼重播

```sh
# 把錄到的檔交給 ht-replay trace（同 fixture 的選項）
cargo run -p ht-replay --features dev --bin ht-replay -- trace /path/to/trace.jsonl \
    --in-process --data "$HT_TESTDATA"
# 或 spawn 真 ht-engine 子行程：
cargo run -p ht-replay --features dev --bin ht-replay -- trace /path/to/trace.jsonl \
    --engine target/debug/ht-engine --data "$HT_TESTDATA"
```

`ht-replay trace` 用 raw driver 原樣送每個 `HostEvent`，逐欄比對 `frame`
（route／action／preedit／candidates／highlighted／navigating／composing／
committed／english／handled／revision）；不同就指出第幾則與欄位。系統側
`system` 欄位與 `kind: "system"` 行不影響重播。

重現的前提：**同一份資料包與同一組會影響 host frontend 的設定**。
- engine trace 的 header `settings` 帶了能拿到的 `neural`／`learning`；
  `ht-replay trace` 的 `settings` 欄位（同 fixture：`neural`、`learning`、`english`）
  省略時用預設（不指定 neural、learning=false、english=false），重播時每條
  trace 也先送 `ResetPersonal` 清學習資料。錄製當時若學習資料或使用者
  `settings.json` 不同（`toggle_key`、`ctrl_punctuation` 等），frame 可能不同；
  先用相同的資料與設定重播，真的不一致就從第幾則的欄位差異判斷是設定還是
  行為漂移。
- TSF trace 的 `settings` 是 `{}`（adapter 不讀使用者的設定檔）；TSF 錄的
  開頭是 HostEvent 序列，`Hello` 是 `ht-replay` 自己補的，所以錄製中若引擎
  重連（新的 session）或 TIP 重新 Activate，重播會從第一則開始對上新
  session 的狀態而對不上；遇到重連請改開新的 `HT_TSF_TRACE_PATH` 重錄。
- engine trace 多 session 時每個 session 一個檔，各自獨立重播。

## 隱私警告

- **Blocked／安全模式**：引擎本來就收不到密碼欄的按鍵（TSF 的 `allowed()` 在
  送 IPC 前擋掉）；engine recorder 也看不到。TSF recorder 只寫
  `{"kind":"blocked_key","note":"blocked key withheld"}`（`recorder::key_context`
  對 `FieldClass::Blocked` 回固定摘要，不含 vk／scan／text），以及
  `HostEvent::Focus{field: "blocked"}` 的欄位類別。
- **Normal／Private 欄位會含使用者輸入**：`Key`／`Probe` 事件的 `text`、`raw_key`
  的 `text`、`frame` 的 preedit／候選、`imm32_passthrough` 的 `text` 都是使用者
  打的字；trace 檔等於輸入紀錄。不要放 repo、不要貼到 issue，用完刪掉。
- 檔案權限：TSF recorder 建檔後把 ACL／權限收緊成只有目前使用者（Windows
  protected DACL、Unix 0600；與 `tsf.log` 同一套 `log::restrict_private_file`）。
  engine recorder 不改指定路徑的權限，請自己把 `HT_TRACE_PATH` 指到使用者目錄
  （例如 `%LOCALAPPDATA%\hachitype\trace.jsonl`／`$XDG_STATE_HOME/hachitype/`）
  而不要放共用目錄。
- 兩個錄製器都只在使用者明示設定環境變數時才寫檔，不預設一直錄。

## 測試與驗證範圍

- Engine recorder：
  - `crates/ht-engine/src/recorder.rs` 單元測試（session 檔名、header／事件行、
    多 session、寫失敗停錄、關閉時不建檔）。
  - `crates/ht-engine/tests/recorder.rs`：真的 `Engine::handle` 走
    `Request::Host`／`Response::Host` 錄出檔、header／events／frame、握手前
    被擋的事件不錄、第二個 session 另開檔且順序保留、env 關閉不寫檔、錯 env
    （父目錄不存在）不弄壞輸入路徑。
  - `crates/ht-replay/tests/trace_recorder.rs`：真資料＋`InProcessBackend` 錄檔，
    `Trace::parse`／`Trace::load` 後 `run_trace`（`ht-replay trace` 的同一條路）
    frame 逐欄相同；改壞一則 frame 會紅並指出 `route`／`revision`。需要真資料，
    缺資料走 `report_missing`；debug 資料載入約 40 秒。
- TSF recorder（跨平台）：`crates/ht-tsf/src/recorder.rs` 單元測試（JSONL
  行、事件行 `system`、blocked 欄位 redaction、scan code、寫失敗停錄、停用時
  不建檔）；`session.rs` 的 `debug_recorder_writes_host_events_and_frames`
  （mock transport 走真的 `Session::host`，驗 `event`／`frame`／`system`
  寫進同一行）。
- Windows 專屬 hook：只在 Linux 上驗 `x86_64-pc-windows-msvc` 與
  `i686-pc-windows-msvc` 的 `--all-targets` check／clippy；**沒有 Windows
  實機 runtime 驗證**（service 的按鍵路徑、hotkey、IMM32、CUAS 旁註都只有
  型別與 lint 證明，實際寫出的檔案要在 Windows debug 建置手動跑過才確認）。
- release 建置：錄製模組與 hook 都由 `cfg(debug_assertions)` 排除；`cargo check
  --release` 仍要過（沒有殘留引用）。

## 已知限制

- 沒有 debug-only 的 engine CLI 選項，只用環境變數（不改正式 CLI 介面）。
- 不做檔案輪替／大小上限：一次錄製一個 session 一個檔，長時間錄製會長大；
  debug 用途請自行控制。
- TSF recorder 的 thread-local 狀態在行程內只初始化一次；第一次啟用後改環境
  變數不會重讀（重開套用程式才生效）。
- `ht-replay` 的 trace 重播不看 `time_ms`；時間只留下做診斷。
- 不在這裡做：把 trace 自動轉 fixture、corpus 產生、或從 trace 產生 golden。
