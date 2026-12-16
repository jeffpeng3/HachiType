# ht-proto 協定規格（v8，凍結）

本文件是 wrapper 與 `ht-engine` 之間的介面契約。**v8 已凍結**：新增欄位必須是
可忽略的（`Option` 或 `default`），不得改變既有欄位語意；不相容的變更要升到
下一個版本，並同步更新本文件與 `PROTOCOL_VERSION`。

## 1. 傳輸

| 平台 | 傳輸 | 狀態 | 程式 |
|---|---|---|---|
| 全部 | stdio | 已實作 | `crates/ht-engine/src/main.rs` |
| Linux／macOS | AF_UNIX local socket（Linux abstract namespace；macOS／其他 Unix 是 `/tmp/` 路徑；`--socket <path>`） | 已實作 | `crates/ht-engine/src/main.rs` |
| Windows | named pipe（`--socket` 或 `--supervise`） | 已實作 | `crates/ht-engine/src/pipe_listener.rs` |

Windows 的 `--socket` 只取最後一段，掛到 `\\.\pipe\`；`--supervise` 沒給
`--socket` 時由 `ht_transport::resolve_pipe_name()` 依 SID 尾段決定名稱。

每條連線由一個 worker thread 服務，同連線內的請求序列處理；不同連線可以
並行。斷線後可重連，新連線會拿到新的 session id；需要保留組字狀態的外殼要
自行重播或接受空白狀態。同時連線預設上限 64，可用 `--max-connections` 調整；
超過時引擎直接關閉新連線並寫 log，既有連線不受影響。

## 2. 訊框

```text
[ u32 little-endian length ][ JSON payload ]
```

| 規則 | 值 |
|---|---|
| 長度前綴 | 4 bytes，小端，只算 payload |
| payload 編碼 | UTF-8 JSON（serde） |
| 長度上限 | 預設 1 MiB，可用 `--max-frame` 調整，硬上限 8 MiB |
| 0 長度 | 拒絕（`BadFrame`） |
| 超長 | 拒絕（`FrameTooLarge`），讀完前不配置緩衝 |
| 逾時 | socket 接收逾時只重新 poll，已讀的前綴／payload 進度保留 |

讀取端用一個連線專屬的 `FrameReader`：4 bytes 前綴與 payload 分開累積。
接收逾時（250ms）不是協定錯誤，下一次讀取會從中斷處接續，不會把 payload
中間當成下一個訊框的長度前綴。空訊框、超長訊框、配置失敗或訊框中途 EOF 會
把這條連線標成終止狀態，之後重試一律回同一個錯誤；呼叫端應直接關線。

## 3. 版本

`PROTOCOL_VERSION = 8`。

版本 8 新增 host frontend 協定：`{"op":"host","event":{...}}` 送原始
`HostEvent`（按鍵／keyup／probe／焦點／候選點選／停頓／切換／組字終止／
組字改寫），回應是 `Host`：帶 `HostFrame`（`route`、`action`、`committed`、
`state`、`revision`、`english`），`state` 沿用既有 `State`／`Committed`
形狀（`handled`、`candidates`、`segments` 等都在）。host wire 型別住在
`ht-proto`（`ht_engine::host` re-export，保持 API）。版本 8 也恢復舊 wrapper
的 `{"op":"toggle"}`（委派到 HostSession 切換中英，回 `State`）。握手只接受
版本 8。

`ht-tsf` 自版本 8 起只用 `host` op：按鍵探測／按下／放開、焦點、候選點選、
停頓與中英切換都是 `HostEvent`，回應的 `HostFrame` 是唯一決策來源；adapter
不再自己判斷哪個鍵要送、要不要先送出組字，也不再自己保存中英模式。

版本 7 是不相容變更：刪除 `restore` op。使用者決定不做 crash 後的組字恢復：
引擎重連時外殼把目前的組字 commit 給應用程式再清空（與失焦同一語意），
之後的按鍵從新 session 開始。舊外殼送的 `restore` 訊框由 `unknown` 接住並回
`unknown_op`，不會斷線。

版本 6 把「逾時」與「斷線」解耦：請求與回應多了 `id`（見 §4 的
`RequestEnvelope`／`ResponseEnvelope`）。外殼幫每個請求配一個單調遞增的
`id`（從 1 開始），引擎在所有回應（含 `error`、`acknowledged`、`ready`、
`state`、`committed`）原樣回帶同一個 `id`。外殼讀回應時依 `id` 比對：與目前
等待中的請求相符才處理；較舊的回應是逾時後遲到的，依 `id` 丟棄並記 log，
不再當成後續請求的答案。因此請求逾時只需要放棄等這一鍵，**不必關連線**，
session 保留，下一鍵直接可用。沒有請求背景的協定錯誤（`bad_frame`、
`frame_too_large`）沒有 `id`。舊訊框沒有 `id` 時預設為 0；握手只接受目前
版本，舊引擎不會回帶 `id`，新外殼無法比對回應，必須明確拒絕。

版本 5 起 `State` 一律帶 `committed`（沒有送出時省略）與明確的 `handled`；
`committed` 回應新增 `post_state`，直接帶 commit 後的完整 `State`。舊 wrapper
可以忽略未知欄位，但 `handled = null` 只保留給版本 5 以前的引擎；握手仍只
接受目前版本。版本 4 是不相容變更：`ErrorCode` 新增 `not_handshaked` 與
`ownership`，舊 TSF 的 serde 沒有 catch-all，收到新錯誤碼會解析失敗；
`Shutdown` 改回空快照（仍是 `State`，保留 `rows`／`columns`，不帶組字與候選）。

握手規則：

1. wrapper 先送 `Hello { protocol: 8, client: "<name/version>" }`
2. 引擎比對版本，不同就回 `Error { code: "version_mismatch" }` 並關閉連線
3. 相同則回 `Ready { protocol: 8, engine: "<name/version>", session: <id> }`

`Ready.session` 是這條連線的 session id，第一條連線從 1 開始；舊引擎沒有這個
欄位時，反序列化預設為 1。外殼後續送 `close` 時要帶自己的 id，不能共用別條
連線的 session。

`Ready` 只有 `protocol`、`engine` 與 `session`，沒有 `max_frame`、`features`
或能力清單。訊框上限仍由雙方的 `--max-frame` 決定；部分能力旗標要另外送
`health`，從 `HealthInfo.capabilities` 讀取，見 §4。

沒有握手時只允許 `hello`、`ping`、`health`。其他請求（含 `apply_settings`、
`drain`、`reset_personal`、`shutdown`）一律回
`Error { code: "not_handshaked", message: "尚未完成握手" }`，引擎寫一行 log
記錄 op 與原因。握手完成後同樣的 op 才生效。

## 4. 訊息

### Request

版本 6 起每個請求可以帶 `id`：外殼配發的單調遞增正整數，引擎在回應原樣回帶。
`id` 與 `op` 並存（`RequestEnvelope`），不帶 `id` 的舊訊框預設為 0。

```json
{ "id": 7, "op": "hello", "protocol": 8, "client": "ht-tsf/<version>" }
{ "id": 8, "op": "key", "key": { ... } }
{ "op": "snapshot" }
{ "op": "commit" }
{ "op": "ping" }
{ "op": "health" }
{ "op": "close", "session": 1 }
{ "op": "reset_personal" }
{ "op": "output_simplified", "on": true }
{ "op": "shutdown" }
{ "op": "host", "event": { "kind": "key", "text": "j" } }
{ "op": "toggle" }
```

`key` 的形狀見 `ht_core::Key`／`KeyCode`。中英切換由新 adapter 用
`host` 的 `toggle` 事件；舊的 `{"op":"toggle"}` 在 v8 恢復，委派到同一條
session 的 HostSession 切換中英並回 `State`。未定義的 `op` 由 `unknown` 接住
並回 `UnknownOp`，不會斷線。

`host` 的 `event` 是 `HostEvent`（`kind` 標籤）：`key`、`key_up`、`probe`、
`focus`、`select`、`idle`、`toggle`、`composition_terminated`、
`composition_changed`。回應是：

```json
{ "op": "host", "frame": {
  "route": "key", "action": "consume",
  "committed": "我",
  "state": { "op": "state", "preedit": "ㄨㄛˇ", "cursor": 3, "candidates": [], "handled": true },
  "revision": 7, "english": false
} }
```

`HostFrame.state` 是既有的 `State` 或 `Committed`；`revision` 是畫面版本，
候選點選要帶回同一個值；`probe` 不改狀態也不推進 revision。`probe` 的回應可能
帶 `"commit_first": true`（省略時為 `false`）：這表示 `action` 是 `pass`，但
adapter 必須先送一次同一個 `Key`（例如組字中的 `PageDown`）讓引擎 commit 目前
組字，再把原按鍵交還宿主；真正的 `Key` 事件本身已 commit 完，不會再帶這個欄位。

以下是 0c adapter 的擴充 op，自協定版本 3 起提供，沿用至今；每個都是獨立
variant，不改變既有請求的 JSON 形狀。版本 7 刪除 `restore`：重連時外殼把組字
commit 給應用程式再清空，不做組字恢復；舊訊框由 `unknown` 接住並回
`unknown_op`。

| `op` | 狀態 | 回應 | 程式 |
|---|---|---|---|
| `host` | 已實作，host frontend 事件（見上） | `Host` | `crates/ht-engine/src/lib.rs`、`crates/ht-proto/src/host.rs` |
| `toggle` | 舊 wrapper 相容 op，切換 HostSession 中英 | `State` | `crates/ht-engine/src/lib.rs` |
| `ping` | 已實作 | `Acknowledged` | `crates/ht-engine/src/lib.rs` |
| `health` | 已實作，回連線數、session 數、pid 與能力旗標 | `Health` | 同上 |
| `close` | 已實作，只允許關自己的 session | `Acknowledged`／`Error` | 同上 |
| `reset_personal` | 已實作，清空共用學習紀錄並存檔 | `Acknowledged` | 同上 |
| `output_simplified` | 已實作，設目前 session 的輸出字形；沒有 tw2s 轉換器時不會生效 | `State` | 同上 |
| `drain` | 已實作，flush 後中斷所有連線 | `Health` | 同上 |
| `apply_settings` | **部分**：介面收下設定並回 `Health`，引擎沒有套用 | `Health` | 同上 |
| `vocab` | **未實作**，回 `unsupported` | `Error` | `crates/ht-proto/src/lib.rs` 的 `Request::Vocab` |
| `context`／`mode`／`caps_lock` | **未實作**，回 `unsupported` | `Error` | 同上的 `Request` 變體 |

`unsupported` 與 `unknown_op` 不同：前者代表引擎認得這個 op，但這個版本還沒
實作；後者是協定完全不認得。

### Response

版本 6 起每個回應帶 `id`：引擎從請求原樣回帶（`ResponseEnvelope`）。外殼讀到
`id` 與目前等待中的請求不符的回應時，代表那是先前逾時請求的遲到回應，直接
丟棄並記 log。沒有請求背景的協定錯誤沒有 `id`。

```json
{ "id": 7, "op": "ready", "protocol": 8, "engine": "ht-engine/<version>", "session": 1 }
{ "id": 8, "op": "state", "preedit": "ㄨㄛˇ", "cursor": 3, "candidates": ["我", "窩"],
  "details": [
    { "reading": "ㄨㄛˇ", "source": "lexicon", "cost": 12 },
    { "reading": "ㄨㄛ", "source": "personal", "cost": -3, "learned": true }
  ],
  "segments": [
    { "start": 0, "end": 3, "mode": "zhuyin", "script": "bopomofo" }
  ],
  "highlighted": 1,
  "cursor_rune": 3, "suggestion": null, "label": null, "navigating": false }
{ "id": 9, "op": "committed", "text": "我", "post_state": { "op": "state", "preedit": "", "cursor": 0, "candidates": [], "handled": true, "committed": "我" } }
{ "op": "error", "code": "bad_frame", "message": "..." }
{ "op": "health", "info": { "connections": 1, "sessions": 1, "pid": 1234,
  "capabilities": { "personal_persist": true, "output_simplified_live": true } } }
{ "op": "acknowledged", "session": 1 }
```

`State` 的欄位：

| 欄位 | 型別 | 語意 |
|---|---|---|
| `preedit` | string | 目前組字字串 |
| `cursor` | usize | 游標位置（Unicode scalar 數）。**只為相容而留** |
| `candidates` | string[] | 候選字面，順序即顯示順序 |
| `details` | CandidateDetail[] | 與 `candidates` **等長、同序**；空時省略 |
| `segments` | SegmentInfo[] | 組字片段，依序涵蓋整段 `preedit`；空時省略 |
| `highlighted` | usize | 目前高亮的候選索引；0 時省略 |
| `cursor_rune` | usize | 游標的權威位置（Unicode scalar 數）；0 時省略 |
| `suggestion` | string? | Tab 會接受的補全尾綴 |
| `label` | string? | 目前高亮候選的顯示原因 |
| `navigating` | bool | 是否在明確的候選選取模式 |
| `rows` | usize | 候選窗一頁最多幾列；0 時省略，舊引擎視為十列 |
| `columns` | usize | 候選窗一列最多幾項；0 時省略，舊引擎視為單欄 |
| `menu` | MenuState? | 開啟中的符號／表情選單；沒有開選單時省略 |
| `output_simplified` | bool? | 這條 session 目前是否輸出簡體字；舊引擎沒有這個欄位時省略，外殼退回 `health` 的值 |
| `committed` | string | 這次回覆送出的文字；沒有送出時省略 |
| `handled` | bool? | `true` = 引擎吃掉請求；`false` = 請外殼轉送。版本 5 起引擎一律填值，`null` 只保留給舊引擎 |

**游標**：`cursor_rune` 是權威值，單位是 Unicode scalar value（rune）。`cursor`
沿用版本 1 的定義，值是 `preedit` 的字元數，只為舊 wrapper 相容而保留。需要
UTF-16 位移的外殼請自己從 `cursor_rune` 換算，不要假設 `cursor` 會反映真實
游標位置。

**候選對齊**：`details` 與 `candidates` 由同一個候選向量產生，長度與順序必然
一致；`details[i]` 描述的就是 `candidates[i]`。這是 wrapper 唯一的假設，wrapper
不應自行重排候選。

### committed

`Committed` 表示這次請求真的送出了文字。版本 5 起一定帶 `post_state`，它是
commit 之後的完整 `State`（同樣有 `committed`、`handled` 與清空後的 preedit）；
外殼直接套用，不得自己從舊畫面推導。舊引擎沒有 `post_state` 時，外殼只能
退回舊的「文字 + handled=true」行為。

### MenuState

符號選單（`` ` ``／快捷鍵）或表情選單（`=`／快捷鍵）開著時才出現。`candidates`、
`highlighted`、`rows`、`columns` 照一般候選攜帶目前分頁的項目；這一組欄位只描述
選單種類與分頁列。

| 欄位 | 型別 | 語意 |
|---|---|---|
| `kind` | string | `symbols` 或 `emoji` |
| `title` | string | 分頁列上方的標題；可空 |
| `tabs` | string[] | 分頁名稱，順序即顯示順序 |
| `tab` | usize | 目前分頁索引，從 0 起算 |

沒有選單時整個 `menu` 欄位省略，舊 wrapper 看到的 `State` 形狀不變。選單開著時
`candidates` 可能非空但 `navigating` 仍為 `false`；外殼要以 `menu` 是否存在決定
是否顯示，不能只看 `navigating`。

### CandidateDetail
| 欄位 | 型別 | 語意 |
|---|---|---|
| `reading` | string | 讀音。注音為ㄅㄆㄇ，日文為平假名 |
| `source` | string | `lexicon`、`personal`、`predicted` 或 `literal` |
| `cost` | i32 | 路徑成本，**越小越優先** |
| `learned` | bool | `source == personal` 時為 `true`；`false` 時省略 |
| `pos` | string? | 詞性名稱；沒有詞性時省略 |
| `key` | string? | 選字鍵標籤；所有來源都由核心填好，舊引擎省略 |
| `note` | string? | 顯示附註；所有來源都由核心填好，舊引擎省略 |

`cost` 是 MeCab 語意的整數路徑成本，可以是負數，**不是機率**，也不適合直接
相加比較不同長度的候選。只供除錯與排序說明；顯示順序已由核心決定。

`pos` 的來源是日文詞典 pack 的 POS 表，名稱例如 `名詞,普通名詞,一般,*`。
核心的候選只保存 POS id，名稱在映射線格式時查共用的名稱表，不會為每個候選
複製字串。注音詞典沒有詞性，**注音候選一律不帶 `pos`**；wrapper 不得用空的
`pos` 推測詞性。日文候選的 POS id 取第一個文節的第一個詞段（主要詞）。

`key` 與 `note` 由核心對所有來源填好：`key` 是頁內選字鍵 `1`–`9`、`0`，
`note` 目前是讀音。舊引擎省略這兩個欄位時，wrapper 才依位置補 `1`–`0`，
附註退回 `reading`；不要依語言另外決定要不要畫編號。

`source` 的線格式：

| 值 | 意義 |
|---|---|
| `lexicon` | 系統詞典 |
| `personal` | 使用者詞庫或學習結果 |
| `predicted` | 由前文預測 |
| `literal` | 原樣輸出的字面（英文、符號、數字） |

### SegmentInfo

| 欄位 | 型別 | 語意 |
|---|---|---|
| `start` | usize | 片段起點（含），**rune** 位移 |
| `end` | usize | 片段終點（不含），**rune** 位移 |
| `mode` | string | `zhuyin`、`japanese`、`english` 或 `mixed` |
| `script` | string | `bopomofo`、`kana`、`han`、`latin`、`digit`、`symbol`、`mixed` 或 `other` |

核心內部的片段邊界是 UTF-8 byte 位移，線上一律換成 rune，wrapper 拿到後可
直接對應 UTF-16 轉換後的索引。片段依序相接、不重疊，第一個 `start` 為 0，最後
一個 `end` 等於 `preedit` 的 rune 長度。

`mode` 沿用核心 `Mode` 的語意：`zhuyin` 是注音輸入、`japanese` 是日文羅馬字、
`english` 是英文直出、`mixed` 由分段器逐段判定。純 Latin 片段在核心屬於
`Mixed` 模式，因此會看到 `"mode": "mixed"` 搭配 `"script": "latin"`。

### ErrorCode

| 值 | 意義 |
|---|---|
| `version_mismatch` | 握手版本不同 |
| `bad_frame` | JSON 解碼失敗或缺少欄位 |
| `frame_too_large` | 超過長度上限 |
| `unknown_op` | 不認得的 `op` |
| `unsupported` | 引擎認得這個 op，但目前版本還沒實作 |
| `internal` | 引擎內部狀態不允許或內部錯誤 |
| `not_handshaked` | 這條連線尚未完成握手，請求被拒絕 |
| `ownership` | session 不存在，或不屬於這條連線 |

## 5. 生命週期

```text
連線建立
  │
  ├─ Hello ──▶ Ready
  │
  ├─ Key ─────▶ State（一般按鍵）
  │             └─ Enter 且提交文字非空 ──▶ Committed
  ├─ Snapshot ▶ State
  ├─ Commit ──▶ Committed（文字可能為空字串）
  │
  └─ Shutdown ▶ State（空快照，回完後行程結束）；或直接關閉連線
```

| 請求 | 回應 |
|---|---|
| `hello` | `ready`；版本不符時 `error` 後關線 |
| `key` | `state`；Enter 且有可提交的文字時 `committed` |
| `snapshot` | `state` |
| `commit` | `committed`，`text` 可為空字串 |
| `ping`／`close`／`reset_personal` | `acknowledged` |
| `health`／`apply_settings`／`drain` | `health` |
| `output_simplified` | `state` |
| `shutdown` | `state`（空快照），之後行程結束 |
| 未實作的擴充 op | `error`（`unsupported`） |
| 不認得的 `op` | `error`（`unknown_op`） |

規則：

- 一般 `Key` 都回完整 `State`，wrapper 不需要自己維護組字狀態。
- Enter 且引擎提交了非空文字時回 `Committed`，不是 `State`；wrapper 要同時
  處理這兩種回應。
- `Commit` 後組字區清空，回 `Committed { text }`。
- 取消（Esc）由核心處理，回應仍是 `State`。候選窗開著時只關窗，暫存注音還在
  時只清暫存，最後才清整段組字；wrapper 要連送直到 `preedit` 變空。
- 引擎不會主動推送訊息；wrapper 以請求／回應為單位。`Shutdown` 目前會先回
  一個空 `State`（保留 `rows`／`columns`，不帶組字與候選）再結束行程。

## 6. 效能預算

| 項目 | 值 |
|---|---|
| 一般按鍵往返 | < 5 ms（不含神經模型） |
| 神經模型觸發時 | 目標 p50 < 60 ms、互動硬上限 60 ms（批次 180 ms） |
| 逾時行為 | 回退統計結果，回應不延遲 |

## 7. 已知限制（v8）

1. `Ready` 沒有 `max_frame` 與 `features`。訊框上限只能靠雙方 command line
   一致；能力旗標只能另外送 `health` 讀 `capabilities`。
2. 沒有 `undo`／`forget` 請求。`Session::undo_learning` 與
   `Session::forget_word` 已在核心實作，但協定沒有入口。
3. 沒有滑鼠事件（點選候選需由 wrapper 轉成 `Key` 序列或自行實作選取）。
4. 沒有主動通知（學習完成、模型狀態等）。
5. 沒有「候選窗是否開啟」旗標，只能用 `candidates` 是否為空推測。
6. `apply_settings` 只收下設定，沒有執行期套用；`vocab`、`context`、`mode`、
   `caps_lock` 回 `unsupported`。
7. 一條連線內的請求序列處理；多條連線已可並行，但組字狀態按 session 隔離，
   跨應用程式共用時仍要由 wrapper 決定焦點切換的行為。
8. 沒有 Linux／macOS adapter crate：`ht-transport` 已支援 AF_UNIX local socket（Linux abstract namespace／macOS `/tmp/` 路徑）；
   adapter 尚未實作，未來用 `ht-fcitx5`／`ht-ibus`／`ht-macos`。

### 尚未提供

以下資訊目前不在協定內，wrapper 不應從現有欄位推測：

1. **學習證據權重**：只有 `learned` 布林值，沒有次數、時間、來源證據或權重。
2. **模型候選來源**：無法分辨候選是統計解碼或神經模型產生，`source` 只描述
   詞典／個人／預測／字面四類。
3. **注音詞性**：注音詞典沒有詞性，`pos` 一律省略；這個欄位只描述日文候選。

## 8. 變更流程

1. 先改本文件，標明是「新增」還是「不相容」；改線格式前先更新
   `crates/ht-proto/tests/fixtures/` 的手寫 fixture。
2. 新增：加 `#[serde(default)]` 欄位，保持舊 wrapper 可解析。
3. 不相容：`PROTOCOL_VERSION` 加一，並在文件的變更記錄寫下差異。
4. 同步更新 `crates/ht-proto/src/lib.rs` 的 doc comment 與測試 fixture。

## 9. 變更記錄

| 版本 | 日期 | 變更 |
|---|---|---|
| 1 | 2026-11-19 | 初版：Hello／Key／Snapshot／Commit、長度前綴 framing |
| 2 | 2026-11-20 | `State` 新增 `cursor_rune`、`suggestion`、`label`、`navigating`；新增 `Shutdown` 與 `Unknown`；錯誤碼改為列舉 |
| 3 | 2026-11-20 | `State` 新增 `details`（與 `candidates` 等長同序）、`segments`（rune 位移）、`highlighted`；`CandidateSource` 提供 snake_case 線格式；文件明訂 `cursor_rune` 為權威值。同日補充：`CandidateDetail` 新增選填 `pos`，日文候選帶 pack 的詞性名稱，注音一律省略 |
| 3 擴充 | 2026-11-25 | 新增 `ping`、`health`、`close`、`reset_personal`、`apply_settings`、`drain`、`vocab`、`context`、`mode`、`caps_lock`、`output_simplified`；`Ready` 新增 `session`，`ErrorCode` 新增 `unsupported`。既有欄位與 op 不變 |
| 3 擴充 | 2026-11-26 | `State` 新增選填 `rows`／`columns`；`CandidateDetail` 新增選填 `key`／`note`，核心對所有來源填好，舊 wrapper 可忽略 |
| 3 擴充 | 2026-11-27 | `State` 新增選填 `menu`（`kind`、`title`、`tabs`、`tab`），選單開著時帶分頁列；沒有選單時省略 |
| 4 | 2026-12-05 | 不相容：`ErrorCode` 新增 `not_handshaked`、`ownership`（舊 TSF 的 serde 無 catch-all 會解析失敗，握手須拒絕 v3）；`Shutdown` 回應改為空快照（仍是 `State`，保留 `rows`／`columns`） |
| 4 擴充 | 2026-12-05 | `State` 新增選填 `output_simplified`：這條 session 目前的字形開關。舊引擎沒有時外殼退回 `health`；沿用版本 4 |
| 5 | 2026-12-06 | `State` 新增 `committed`；`handled` 改為引擎必填的權威欄位（`null` 只留給舊引擎）；`Committed` 新增 `post_state`（commit 後的完整 `State`） |
| 6 | 2026-12-08 | 不相容：請求與回應新增 `id`（`RequestEnvelope`／`ResponseEnvelope`，外殼配發、引擎原樣回帶）；外殼依 `id` 丟棄遲到回應，請求逾時不再關連線，session 保留。握手只接受版本 6 |
| 7 | 2026-12-08 | 不相容：刪除 `restore` op 與 `MAX_RESTORE_BYTES`。使用者決定不做 crash 後的組字恢復：連線失敗時外殼把組字 commit 給應用程式再清空（與失焦同一語意），之後的按鍵從新 session 開始。舊 `restore` 訊框由 `unknown` 接住並回 `unknown_op`。握手只接受版本 7 |
| 8 | 2026-12-16 | 新增 `host` op（`HostEvent` → `HostFrame`），host wire 型別移到 `ht-proto`；恢復舊 wrapper 的 `toggle` op（委派 HostSession）；握手只接受版本 8 |
