# 核心、引擎與 wrapper 的邊界

## 形狀

```text
wrapper（各平台獨立）                  引擎行程
  TSF DLL ─┐                          ht-engine ── ht-proto ── ht-core
  候選窗   ├─ client crate ── proto ──┘    │
  設定程式 ┘   ht-transport                  ├── ht-core ── ht-data
                                           │      ├── ht-infer
                                           │      ├── ht-ja（Jinen）
                                           │      └── ht-zh（注音選字）
                                           ├── ht-settings
                                           └── ht-transport（pipe 名稱規則）

ht-tsf ── ht-proto、ht-tsf-register
ht-tsf-smoke ── ht-proto、ht-transport
ht-settings-ui ── ht-data、ht-settings
ht-cli ── ht-core、ht-data、ht-infer、ht-ja、ht-zh、ht-eval、ht-engine、ht-testdata（開發工具）
ht-jadic ── Mozc 匯入與 pack v2 寫出          （資料匯入）
ht-englishpack ── ht-core                      （英文詞表建置）
ht-infer ── candle 共用 primitive（GGUF／量化矩陣乘法）
ht-ja ── ht-infer、candle（Jinen）
ht-zh ── ht-infer、candle（注音選字）
ht-settings ── ht-core 的輸入習慣規則            （設定資料模型）
ht-platform ── wrapper 契約                    （引擎尚未依賴它）
```

相依方向是單向的：

- `ht-proto` → `ht-core`；線格式直接重用核心的 `Key`、`Mode` 與 `Snapshot`。
- `ht-transport` → `ht-proto`；client 不依賴核心。
- `ht-engine` → `ht-core`、`ht-data`、`ht-ja`、`ht-proto`、`ht-settings`、`ht-transport`。
- `ht-core` → `ht-data`、`ht-infer`、`ht-ja`、`ht-zh`；神經 runtime 的 worker 在 `ht-core`。
- `ht-ja`／`ht-zh` → `ht-infer` 與 candle，不依賴 `ht-core`。
- `ht-eval` 不依賴 `ht-core`，轉換器由呼叫端注入。
- `ht-settings` → `ht-core`，只為了共用輸入習慣規則表。
- `ht-tsf` → `ht-proto`、`ht-tsf-register`；`ht-tsf-smoke` → `ht-proto`、`ht-transport`。
- `ht-settings-ui` → `ht-data`、`ht-settings`，不經過 client crate。

Linux／macOS adapter 尚未實作；`ht-transport` 已支援 AF_UNIX local socket（Linux abstract namespace／macOS `/tmp/` 路徑），未來分別建立 `ht-fcitx5`、`ht-ibus`、`ht-macos`，不建 `ht-linux`／`ht-mac`。

workspace 目前 22 個成員：`ht-core`、`ht-testdata`、`ht-data`、`ht-infer`、
`ht-modelgen`、`ht-proto`、`ht-platform`、`ht-eval`、`ht-engine`、
`ht-engine-launcher`、`ht-transport`、`ht-cli`、`ht-jadic`、`ht-englishpack`、
`ht-settings`、`ht-tsf`、`ht-tsf-dll`、`ht-tsf-register`、`ht-settings-ui`、
`ht-tsf-smoke`、`ht-ja`、`ht-zh`。

## 責任

| 元件 | 負責 | 不負責 |
|---|---|---|
| `ht-core` | 注音音節與鍵盤、候選詞格與解碼、注音解碼、日文輸入與解碼、Mixed 路由、session、神經 runtime worker、輸出 | 檔案格式、IPC、任何 OS API |
| `ht-data` | 日文 `HTJADIC` pack v1／v2、注音 `lexicon.bin`／`lm.bin` 的 mmap 讀取、manifest 驗證、連接矩陣與 bigram 查詢 | 匯入與寫檔（屬 `ht-jadic`）、轉換決策 |
| `ht-jadic` | Mozc `dictionary_oss` 解析、去重排序、pack v2 與 manifest 寫出 | 執行期轉換 |
| `ht-infer` | 共用推論 primitive：錯誤型別、量化矩陣乘法、GGUF 載入、張量 helper | 語言特定的 prompt、tokenizer 與輸出解碼 |
| `ht-ja` | Jinen、SentencePiece tokenizer、模型 manifest | 解碼排序、個人化、session |
| `ht-zh` | 中文注音選字模型的 forward 與量化權重載入 | 解碼排序、個人化、session、轉檔 |
| `ht-modelgen` | ONNX → fp32 safetensors → GGUF 的建置期轉檔與 `candle-zh-check` 用的工具函式 | 推論；`ht-engine` 的依賴樹不包含它 |
| `ht-proto` | v7 訊框、請求／回應列舉、版本握手、錯誤碼、候選明細 | 組字狀態 |
| `ht-platform` | `InputHost`、`HostEvent`、`Clock`、`Scheduler` 的語意契約 | 任何視窗或 OS handle |
| `ht-engine` | 每條連線的請求迴圈、握手、資料與模型載入、把按鍵交給 `Session`、個人學習檔載入與 flush | 轉換邏輯 |
| `ht-eval` | 題庫 loader、top-1／top-10／邊界／延遲指標、`Report`、gate | 引擎與資料載入 |
| `ht-testdata` | 測試資料路徑解析；缺資料本機跳過、CI 嚴格模式失敗 | 正式執行期資料 |
| `ht-cli` | 評測（`bench`）、轉換、延遲量測（`bench-perf`）的開發入口 | 產品執行期 |
| `ht-englishpack` | 英文詞表建置與打包 | 執行期轉換 |
| `ht-settings` | 設定與模型包的資料模型、驗證、原子寫檔 | UI |
| `ht-transport` | local socket client（Windows named pipe、AF_UNIX：Linux abstract namespace／macOS `/tmp/` 路徑）、握手、逾時與重連、pipe 名稱規則 | 平台外殼 |
| `ht-tsf` | Windows TSF 文字服務、按鍵 sink、組字與候選窗、D2D／DComp 自繪、`ITfDisplayAttributeProvider` | 轉換決策 |
| `ht-tsf-register` | 共用的 COM／TSF 註冊常式 | COM 匯出（由 `ht-tsf` 提供） |
| `ht-tsf-smoke` | 安裝診斷（doctor）與 `hachitype-doctor/1` JSON | 修改系統註冊狀態 |
| `ht-settings-ui` | 設定程式 GPUI 介面 | 引擎執行期設定 |

## 為什麼分離

1. 核心可在 Linux 上開發與評測，不必每次回到 Windows 驗證。
2. wrapper 只做轉發，崩潰不會把核心一起帶走，宿主程式（explorer）也不承擔
   核心風險。
3. 之後的 Fcitx5／macOS 只需要新的 wrapper，核心與題庫不動。
4. 神經模型用獨立的 worker 執行緒，輸入路徑不必等模型；逾時就回統計結果。

## 神經 runtime 的位置

模型載入與 worker 分在兩層：

| 工作 | 位置 |
|---|---|
| manifest、tokenizer、權重載入 | `ht-engine` 的 `loader.rs` |
| 模型物件與推論 | `ht-zh`／`ht-ja`（candle）；共用 primitive 在 `ht-infer`，ORT 只在對照後端使用 |
| worker 執行緒、請求佇列、互動 60 ms／批次 180 ms 逾時、舊請求丟棄 | `ht-core` 的 `session/neural.rs` |
| 門檻判斷、五條輸出驗證、回退統計 | `ht-core` 的 `Session` |

`SessionConfig` 只持有 `NeuralRuntime` 的 handle。引擎載入模型後注入
runtime；沒有模型時 handle 是 `None`，轉換完全走統計，不報錯也不阻塞。

```text
按鍵 ──▶ Session::press
           ├─ 讀音起點有詞？──否──▶ 保留かな（不建 lattice、不送神經）
           └─ 是 ──▶ 統計解碼
                        ├─ gap < 460？──否──▶ 回統計結果
                        └─ 是 ──▶ NeuralRuntime 佇列 ──▶ worker（candle）
                                     │                     │
                                     └─ 60 ms 逾時 ───────┴─▶ 回統計結果
                                                            └─ 通過驗證 ──▶ 替換
```

## 協定

- 傳輸：4-byte 小端長度前綴 + JSON（serde）；預設訊框上限 1 MiB，硬上限
  8 MiB；同時連線預設上限 64。
- 版本：`ht_proto::PROTOCOL_VERSION`（目前 `7`），握手不一致即回
  `VersionMismatch` 並收線。
- 請求：`Hello`、`Key`、`Snapshot`、`Commit`、`Shutdown`，另有
  `Ping`、`Health`、`Close`、`ResetPersonal`、`OutputSimplified` 等 0c 擴充 op；
  狀態回應是完整快照，wrapper 不需要自己保存組字狀態。
- 狀態回應的 `State` 另有 `cursor_rune`、`suggestion`、`label`、
  `navigating`、`details`、`segments`、`highlighted`；空值時省略。
- 錯誤：`VersionMismatch`、`BadFrame`、`FrameTooLarge`、`UnknownOp`、
  `Unsupported`、`Internal`。
- 傳輸方式：stdio、AF_UNIX local socket（Linux abstract namespace／macOS `/tmp/` 路徑），Windows 上 `--socket` 或 `--supervise`
  走 named pipe；每條連線一個 worker thread，可並行。
- `Ready` 只有 `protocol`、`engine`、`session`，沒有 `max_frame` 或 `features`。
- wrapper 作者規格見 [`docs/wrapper.md`](wrapper.md)，契約本體見
  [`docs/proto.md`](proto.md)。

## 核心的請求流程

1. wrapper 把平台按鍵轉成 `ht_proto::Key`（語意鍵，不含 OS 鍵碼）。
2. `Engine::handle` 檢查握手後呼叫 `Session::press`。
3. `Session` 依模式走注音、日文或 Mixed 解碼；日文先算統計，必要時再問
   Jinen。回傳含組字文字、游標、候選、明細與片段的 `Snapshot`。
4. `Enter` 或 `Commit` 走 `Session::commit`，回 `Response::Committed`；核心
   保證送出的文字非空，且之後組字狀態已清空。

## wrapper 契約

完整內容見 [`docs/port/ht-platform.md`](port/ht-platform.md)。摘要：

- `InputHost`：`update_preedit(text, cursor_utf16)`、`clear_preedit()`、
  `show_candidates(items, highlight)`、`commit(text)`、`show_status(text)`，
  全部回傳 `Result<(), HostError>`，wrapper 不得 panic。
- `HostEvent`：`FocusLost`、`FocusGained`、`CandidateClicked`、`Scroll`、
  `Timer`；候選點選的索引以整個候選清單為準。
- `Clock`／`Scheduler`：核心只從注入的時間來源取得時間；測試用
  `ManualClock` 與 `FakeScheduler`。
- 游標以 UTF-16 code unit 計算；其餘字串一律 UTF-8 `&str`。
- wrapper 不得在 `InputHost` 方法內同步把事件餵回核心；事件排到下一個回合。
- 核心保證 `commit` 後接 `clear_preedit`，且候選 `highlight` 一定落在
  `items` 範圍內。

`HostCall` 與 `HostEvent` 的 JSON 標籤是契約的一部分；`HeadlessHost` 與
`RecordingHost` 讓測試直接比對呼叫順序。

## 目前的邊界狀況

- `ht-platform` 的契約與測試已完成，但 `ht-engine` 還沒有依賴它。Windows TSF
  外殼已實作（`ht-tsf`、`ht-tsf-register`）。
- `ht-transport` 已是可用的 local socket client（Windows named pipe／AF_UNIX
  local socket：Linux abstract namespace、macOS／其他 Unix `/tmp/` 路徑）；Linux／macOS adapter 尚未實作，未來用 `ht-fcitx5`／`ht-ibus`／`ht-macos`。
- `ht-infer`、`ht-ja`、`ht-zh` 已從舊 `ht-model` 拆出；`ht-core` 仍直接依賴
  `ht-ja`／`ht-zh`。`ht-engine` 啟動時若資料根目錄有 `models/` 就安裝，缺檔只
  警告並維持統計排序。
- 日文預設走 Jinen small 的門檻混合；候選重排模型與標點模型已移除。
- `ht-engine` 正式啟動要求 `--data` 或 `HT_DATA`，並載入注音詞典與日文
  pack；`--allow-empty-data` 才使用空 session，供協定測試與除錯。
- 注音 `lexicon.bin` 與 `build-zh-bigram/lm.bin` 的讀取接在 `ht-engine` 的
  `loader` 與 `ht-cli`；舊 `build-zh/lm.bin` 已退役，`eval zh-golden` 仍讀
  凍結 TSV。
- `ht-settings` 由 `ht-engine` 的 `config` 讀取，啟動時轉成 `SessionConfig`；
  執行期改檔由 watcher 每秒 stat 熱重載，worker 在下一次請求套用，不需要
  重啟引擎。
- 個人學習檔由 `ht-engine` 載入與 flush；預設 `%LOCALAPPDATA%\hachitype\personal.json`，
  可用 `--personal-dir` 改。`personal.json` 只有 engine 可寫；不加跨行程鎖，
  寫入靠原子替換與唯一暫存名。
