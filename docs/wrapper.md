# wrapper 作者規格（協定 v8）

這份文件給寫 Windows TSF、Fcitx5、macOS 外殼的人看。只描述 wrapper 與
`ht-engine` 之間的介面，不需要讀 Rust 原始碼。

契約本體是 [`docs/proto.md`](proto.md)。本文補的是「實作 wrapper 時實際上
會遇到的決策」：誰啟動引擎、按鍵什麼時候送、組字怎麼畫、錯誤怎麼收。

文中標 **未實作** 的能力，目前程式沒有，不能當成可用功能來設計。

## 0. 現況總表

| 能力 | 狀態 | 對應程式 |
|---|---|---|
| stdio 傳輸 | 已實作 | `crates/ht-engine/src/main.rs` |
| AF_UNIX socket | 已實作，限 unix；Linux 是 abstract socket（無檔案節點），macOS／其他 unix 是 `/tmp/` 檔案路徑 | 同上 |
| Windows named pipe | 已實作，`--socket` 或 `--supervise` 走 pipe | `crates/ht-engine/src/pipe_listener.rs` |
| 長度前綴＋JSON 訊框 | 已實作，上限 1 MiB | `crates/ht-proto/src/frame.rs` |
| 版本握手 | 已實作，精確比對 `8` | `crates/ht-engine/src/lib.rs` |
| 按鍵／快照／提交／關機 | 已實作 | `ht-proto` 的 `Request`／`Response` |
| 候選明細與分段 | 已實作，v3 新增；日文候選帶 `pos` | `State.details`、`State.segments` |
| IME 開關 | 引擎沒有這個概念，由 wrapper 自己管 | 無 |
| 設定 | 啟動時讀 `settings.json`；`apply_settings` 只收下未套用 | `crates/ht-engine/src/config.rs`、`lib.rs` |
| 主動通知 | **未實作**，只有請求／回應 | `crates/ht-engine/src/lib.rs` |
| 並行連線 | 已實作，每條連線一個 worker thread | `crates/ht-engine/src/main.rs`、`pipe_listener.rs` |
| `Ready.max_frame` | **未實作**，握手沒有通告上限 | `crates/ht-proto/src/lib.rs` 的 `Response::Ready` |
| `Ready.features` | **部分**：`health` 的 `capabilities` 有旗標，`Ready` 沒有 | `crates/ht-engine/src/lib.rs` 的 `HealthInfo` |
| `undo_learning`／`forget_word` | 核心有方法，協定沒有請求，**未實作** | `crates/ht-core/src/session/mod.rs`；`ht-proto` 無對應 `Request` |
| client crate | `ht-transport` 已實作；Linux／macOS adapter 尚未實作 | `crates/ht-transport` |
| 神經模型（注音選字） | 已接線，資料與模型存在時啟動即安裝 | `crates/ht-core/src/zh/select.rs` |
| 神經模型（日文轉換） | 已接線，Jinen small 預設開啟，逾時回退統計 | `crates/ht-core/src/session/neural.rs` |
| 學習資料持久化 | 已實作，啟動載入 `personal.json`，定期與關線時寫回 | `crates/ht-engine/src/main.rs`、`lib.rs` |
| Windows TSF wrapper | 已實作（x64／x86 DLL），可安裝並用 `Win+Space` 選取；v8 起只送 `host` 事件、照 `HostFrame` 執行 | `crates/ht-tsf` |

## 1. 生命週期

### 1.1 誰啟動引擎

wrapper 啟動引擎，引擎不自我常駐，也不是系統服務。引擎只有一個長期迴圈：
讀請求、回回應。

啟動指令：

```sh
ht-engine --data <資料根目錄> \
          [--socket <路徑或 pipe 名稱>] [--max-frame <bytes>]
```

| 參數 | 說明 |
|---|---|
| `--data <dir>` | 資料根目錄；沒給時讀 `HT_DATA`，兩者都沒有就結束（exit 1） |
| `--socket <path>` | Linux：完整字串原樣當 abstract socket 名稱，不會建立檔案；macOS／其他 unix：取最後一段掛到 `/tmp/`；Windows：取最後一段掛到 `\\.\pipe\`；`--supervise` 不給時用 `hachitype-<SID 尾段>` |
| `--max-frame` | 單一訊框上限，預設 1048576 |
| `--allow-empty-data` | 不載入資料，只給協定測試用；**產品不可使用** |

資料根目錄至少要有：

```text
<root>/build-zh/lexicon.bin        必要，缺了直接啟動失敗
<root>/build-zh/manifest.json      詞典驗證用；`load_zh_bin_lexicon` 會讀
<root>/build-zh-bigram/lm.bin      安裝版必要；存在時載入 bigram，缺檔以詞典-only 啟動
<root>/packs/ja-lexicon-mozc-v2.pack   日文用；缺了退回 ja-src/lexicon/words.tsv
<root>/models/                     選用；有就安裝注音選字與日文模型
<root>/models/external/jinen-v2-small/jinen-v2-small-Q4_K_M.gguf
                                   選用；預設日文神經轉換
```

舊的 unigram-only `build-zh/lm.bin` 已退役，引擎不讀也不再退回；`build-zh-bigram/lm.bin`
缺席時只記 info，以詞典-only 啟動。

日文 pack 與 curated 的 `ja-src/lexicon/words.tsv` 都沒有時，引擎啟動失敗。

啟動會把注音詞典讀進記憶體、mmap 日文 pack，並在 `models/` 存在時載入
注音選字模型與 Jinen。模型缺席只記一次警告，維持統計路徑。不要寫死
timeout；握手完成前把狀態顯示成「初始化中」。Jinen 的載入與推論成本見
`docs/port/neural.md`。

`ht-engine --version` 會印 `ht-engine <版本>（協定 7）` 後結束。這段文字是給
人看的，不是穩定格式。wrapper 判斷版本一律以握手回應為準。

### 1.2 何時啟動

建議在輸入法第一次被啟用時啟動，不要等到第一個按鍵。第一個按鍵才啟動會
讓載入時間直接落在使用者的第一次輸入上。

同一使用者只開一個引擎。Unix socket 與 Windows named pipe 模式可以讓多個
行程共用；stdio 模式的引擎綁在單一 wrapper 行程上，wrapper 結束就結束。

### 1.3 閒置多久關閉

引擎**沒有**閒置計時器，連線開著就永遠等。要不要回收是 wrapper 的政策：

- 以「整個使用者工作階段」為單位計時，最後一次請求後 30 分鐘為合理起點。
- 只有當沒有任何 wrapper 連線、也沒有進行中的組字時才能送 `Shutdown`。
- 關閉後下一次啟用重新啟動並重新握手。

`Shutdown` 會讓整個引擎行程結束，不是只關一條連線。共用引擎時要在 broker
層做引用計數，不能讓某個應用程式關掉全體的引擎。

### 1.4 崩潰後怎麼重啟

引擎可用 `--supervise` 常駐：監督者用 Local mutex 保證單一實例，子行程結束
就依退避重啟（0.5 s、1 s、2 s、5 s、10 s，上限 30 s），health check 失敗走
同一條路徑，log 寫成環狀檔。Windows 預設 `%LOCALAPPDATA%\hachitype\supervisor.log`。

沒有用 `--supervise` 時，引擎沒有 supervisor、沒有 health check、沒有自動重啟。
wrapper 要自己做：

1. 從讀取端拿到 EOF、寫入得到 `EPIPE`，或子行程結束，都算引擎消失。
2. 立刻清掉畫面上的組字與候選，丟棄未送出的按鍵。
3. 用退避重啟：0.5 s、1 s、2 s、5 s、10 s，上限 30 s。
4. 一分鐘內連續失敗 5 次就停止重試，顯示「輸入法無法啟動」，等使用者
   手動排除。
5. 重啟後重新握手。舊的組字狀態無法還原。

反過來，wrapper 自己崩潰時：socket／pipe 模式的引擎會繼續活著，下一條
連線會拿到乾淨的組字狀態。stdio 模式的引擎會因為 stdin EOF 而結束。

### 1.5 多應用程式的現實

`serve_socket` 與 named pipe 接受多條連線：每條連線一個 worker thread，共用
同一份 engine registry，但每個連線有自己的 session。因此：

- 兩個應用程式可以同時各開一條連線，不會互相卡住。
- 同一條連線內的請求仍然序列處理；不同連線之間可以並行。
- 組字狀態按 session 隔離，不會因為另一個應用程式打字而直接被覆蓋；但焦點
  切換時仍要由 wrapper 收掉自己的組字，見 §5.7。

**已實作**：並行連線。

這不代表 wrapper 可以忽略 broker。共用引擎時，若要讓多個應用程式共用同一份
組字狀態，還是應該由 per-user broker 排隊；如果每個應用程式各自一條 session，
則要自己處理焦點切換與收尾。`Shutdown` 仍是全行程操作，不能讓單一應用程式
隨意送出。

### 1.6 責任分界

| 工作 | 負責 |
|---|---|
| 啟動、監控、重啟引擎 | wrapper |
| IME 開關、中英切換 | wrapper |
| OS 按鍵到 `Key` 的轉換 | wrapper |
| 組字區與候選窗的繪製 | wrapper |
| 把 `committed.text` 插入應用程式 | wrapper |
| 焦點遺失時收掉組字 | wrapper |
| 組字狀態、候選排序、學習 | 引擎 |

## 2. 傳輸

### 2.1 選項

| 平台 | 傳輸 | 參數 | 狀態 |
|---|---|---|---|
| 全部 | stdio | 無，預設 | 已實作 |
| Linux | abstract socket（AF_UNIX，無檔案節點） | `--socket <path>`，完整字串即名稱 | 已實作 |
| macOS／其他 Unix | 檔案路徑 socket（`/tmp/<最後一段>`） | `--socket <path>`，取最後一段 | 已實作 |
| Windows | named pipe | `--socket <名稱或路徑>` | 已實作 |

Windows 的 `--socket` 一律取最後一段掛到 `\\.\pipe\`：

| 輸入 | 實際 pipe |
|---|---|
| `ht-engine` | `\\.\pipe\ht-engine` |
| `\\.\pipe\ht-engine` | `\\.\pipe\ht-engine` |
| `C:\tmp\engine.pipe` | `\\.\pipe\engine.pipe` |
| `/tmp/engine.sock` | `\\.\pipe\engine.sock` |
| `\\otherhost\pipe\ht-engine` | `\\.\pipe\ht-engine`（不會連到遠端） |

pipe 用 `PIPE_UNLIMITED_INSTANCES`，每條連線一個 instance；SDDL 的 DACL
授權目前使用者 SID，並**刻意**保留兩個 AppContainer ACE：

```text
D:P(A;;GA;;;<sid>)(A;;GRGW;;;S-1-15-2-1)(A;;GRGW;;;S-1-15-2-2)S:(ML;;NW;;;LW)
```

`S-1-15-2-1` 是 ALL APPLICATION PACKAGES、`S-1-15-2-2` 是 ALL RESTRICTED
APPLICATION PACKAGES；低完整性標籤讓受保護模式宿主也能開啟。這是為了讓
Windows Terminal／UWP 等沙箱宿主連得上引擎，Store App 內才能正常輸入。
**目前沒有 `PIPE_REJECT_REMOTE_CLIENTS`**，文件不再宣稱有；這是待修的權限問題，
見回報。Windows 分支的實際編譯與行為由 CI 的 `windows (msvc)` job 驗證；SDDL、
AppContainer ACE 與 Store／Terminal 的實際連線仍需 Windows 實機確認。

**殘餘風險**：同使用者的 full-trust 程式本來就能連；保留 AppContainer ACE 後，
同使用者的沙箱行程也能連。破壞性 op（`reset_personal`、`shutdown` 等）有
`hello` 握手閘，但沒有身分驗證，所以沙箱程式完成握手後仍可清學習資料或關引擎。
這個取捨是刻意選擇：寧可承擔殘餘風險，也不要讓 Store App 打不出字。

`--supervise` 沒給 `--socket` 時，名稱由 `ht-transport::resolve_pipe_name` 決定，
`ht-tsf`、監督者與子行程共用同一份規則。安裝器的 Run 值因此不帶
`--socket`，避免引擎拿到固定名稱而與 TIP 不同：

| 順序 | 來源 | 值 |
|---|---|---|
| 1 | 環境變數 `HT_IME_PIPE` | 原樣使用（trim 後非空才生效） |
| 2 | `HKCU\Software\hachitype\EnginePipe`（REG_SZ） | 原樣使用 |
| 3 | 目前使用者的 SID | `hachitype-<SID 最後一段>`，例如 `…-1001` → `hachitype-1001` |
| 4 | 取不到 SID | `hachitype`（共用名稱）＋ 一次警告 |

SID 只取最後一段（RID），名稱只含 `[A-Za-z0-9-]`。同一台機器上不同使用者會
得到不同 pipe；同一使用者開兩個 RDP session 仍共用一個名稱，這是已知限制。
要讓自訂名稱同時套用到 IME 與引擎，必須寫進 `HT_IME_PIPE` 或上述註冊機碼，
不能只改一方的 `--socket`。非 Windows 平台沒有 SID，固定用 `HT_IME_PIPE`
或 `hachitype`，不產生警告。

### 2.2 stdio

- 協定走 stdin／stdout，日誌走 stderr。stdout 只能有訊框，不能有其他輸出。
- Windows 上必須把 pipe 設成 binary mode，避免 `\n` 被轉成 `\r\n` 而破壞
  長度前綴與 JSON。
- wrapper 關閉 stdin 就等於要求引擎結束。
- 適合「一個宿主行程一個引擎」；不適合多應用共用。

### 2.3 Unix local socket

底層都是 AF_UNIX，但名稱語意分平台。實作在
`crates/ht-transport/src/transport.rs` 的 `socket_name`／`ns_name`，走
interprocess 的 `GenericNamespaced`：

| 平台 | `--socket <path>` 解讀 | 檔案系統 |
|---|---|---|
| Linux | 完整字串原樣當 abstract namespace 名稱 | **不會建立任何檔案**，`ls` 看不到 |
| macOS／其他 Unix | 取最後一段，掛到 `/tmp/<最後一段>` | 真實的 socket 檔 |

**Linux 上用檔案系統路徑 `connect()` 必定失敗**，即使字串長得像路徑：名稱
只是 abstract namespace 的識別子，沒有檔案節點，路徑 connect 會回
`NotFound`（`ENOENT`）。名稱建議仍沿用 `$XDG_RUNTIME_DIR/hachitype/engine.sock`
或 `/run/user/<uid>/hachitype/engine.sock` 這類每使用者字串；Linux 保留完整
字串，就是為了讓不同使用者天然區隔名稱。

可用的連線寫法（以 `--socket /run/user/1000/hachitype/engine.sock` 為例）：

- 用 `ht-transport`（推薦，見 §10）：`Client::connect` 或 `LocalSocket::connect`
  傳與 `--socket` 相同的名稱字串，內部自動處理 abstract namespace 與 `/tmp/`
  路徑的平台差異。`crates/ht-engine/tests/socket.rs` 的整合測試就是這樣連。
- 原生 Rust 直接連 Linux abstract socket：

  ```rust
  use std::os::linux::net::SocketAddrExt;
  use std::os::unix::net::UnixStream;

  let addr = std::os::unix::net::SocketAddr::from_abstract_name(
      b"/run/user/1000/hachitype/engine.sock",
  )?;
  let stream = UnixStream::connect_addr(&addr)?;
  ```

- 其他語言的 AF_UNIX client 同樣要送「前導 NUL byte＋名稱」的抽象位址，
  不是檔案路徑：C 的 `struct sockaddr_un` 把 `sun_path[0]` 設成 `\0`、名稱
  接在後面；Python 用 `connect(b"\0/run/user/1000/hachitype/engine.sock")`。

名稱上限與啟動行為：

- Linux abstract 名稱上限 107 bytes；108 bytes 以上 `from_abstract_name`
  直接回 `InvalidInput`。macOS／其他 Unix 的 `/tmp/<名稱>` 受檔案路徑
  108 bytes（含結尾 NUL）限制。
- 引擎只做一次 bind，不探測「已經有引擎在監聽」，也沒有專屬錯誤碼：名稱被
  佔用時 bind 失敗，報「監聽 local socket 失敗：<名稱>」後 exit 1。
- Linux 的 abstract 名稱隨行程結束釋放，SIGKILL 也不留殘留，重啟不需要清
  任何東西。
- macOS／其他 Unix 正常結束時，interprocess 的 name reclamation（預設開）
  會刪掉 `/tmp/<名稱>`；被 SIGKILL 時檔案留下，引擎**沒有**清殘留檔邏輯，
  下次啟動會 bind 失敗，要自己刪掉 `/tmp/<最後一段>` 再重啟。
- **TODO（尚未實作）**：沒有 peer credential 檢查。使用者定案「Linux 連線
  驗證先放著」。Linux 的 abstract socket 沒有檔案節點，目錄權限管不到，
  知道名稱就能連，目前沒有防線；macOS 的 `/tmp/` 檔案至少受檔案權限限制。
  所以目前能連上 socket 的行程仍可送 `reset_personal`／`shutdown`。要做時
  在 accept 後用 `SO_PEERCRED` 比對 uid（macOS 用 `LOCAL_PEERCRED`／
  `getpeereid`），不符就關閉連線並寫 log；不要以為現在已經安全。
- 同一條連線內序列處理；多條連線可並行，每條各有 session。斷線後可重連；
  重連要重新握手，拿到新的 session。
- 同時連線預設上限 64（`--max-connections`）；超過時新連線被關閉並寫 log，
  既有連線與 session 不受影響。

### 2.4 訊框

```text
[ u32 little-endian length ][ UTF-8 JSON payload ]
```

| 規則 | 值 |
|---|---|
| 長度前綴 | 4 bytes，小端，只算 payload |
| 長度單位 | bytes，不是字元 |
| 上限 | 預設 1 MiB，可用 `--max-frame` 調整，硬上限 8 MiB |
| 0 長度 | 拒絕，回 `bad_frame` |
| 超長 | 拒絕，回 `frame_too_large`；引擎讀完前不會配置緩衝 |
| 配置失敗 | 回 `frame_too_large`，不 abort 行程 |
| 寫出 | 每個回應立即 flush |

讀取端要「讀滿 4 bytes，再讀滿 length」；TCP 或 pipe 的資料可能分次到達，
不能假設一次 read 就是一個完整訊框。socket 的接收逾時只表示「現在還沒到」，
引擎會保留已讀的前綴／payload 進度並重新 poll，不會把 payload 中間當成下一個
長度前綴。

`--max-frame` 同時套用在讀與寫。送出的訊框超過對端上限就會被拒絕。
沒有能力協商，也沒有在握手裡通告上限；`Ready` 沒有 `max_frame`，保持預設值
最安全。部分能力旗標可以送 `health`，從 `HealthInfo.capabilities` 讀取，但那
不含訊框上限，而且不是所有能力都有對應旗標。

### 2.5 逾時與斷線

引擎不設讀取逾時，連線可以永遠閒置。wrapper 要自己設：

| 動作 | 建議值 | 逾時處理 |
|---|---|---|
| connect | 1 s | 當引擎沒起來，進重啟流程 |
| 一般請求 | 500 ms | 放棄等這一鍵：不重送、不關線；遲到的回應依 `id` 丟棄 |
| `Shutdown` | 2 s | 直接 kill 子行程 |

請求逾時後**不要重送同一個 `Key`**。回應可能已經產生但沒收到，重送會讓
組字多一個字。v6 起逾時只需要放棄等這一鍵：連線與 session 保留，下一鍵
直接繼續；遲到的回應依 `id` 丟棄，不會被當成新請求的答案。引擎真的卡住
（連續多鍵逾時）才照 §1.4 重啟。

## 3. 握手與版本

`PROTOCOL_VERSION` 目前是 `8`，握手時兩邊必須完全相同。版本歷史：

| 版本 | 變更 |
|---|---|
| v4 | 不相容：`ErrorCode` 新增 `not_handshaked` 與 `ownership`；`Shutdown` 改回空快照。 |
| v5 | `State` 一律帶 `committed` 與明確的 `handled`；`Committed` 新增 `post_state`（commit 後的完整 `State`）。 |
| v6 | 請求與回應新增 `id`（外殼配發、單調遞增、引擎原樣回帶）；逾時只放棄等這一鍵，不必關連線。 |
| v7 | 不相容：刪除組字重建 op；斷線時外殼把目前的組字 commit 給應用程式再清空（與失焦同一語意），之後的按鍵從新 session 開始。 |
| v8 | 新增 `host` op（原始 HostEvent → HostFrame），host wire 型別移到 `ht-proto`；恢復舊 wrapper 的 `toggle` op。 |

各版本的欄位細節見 [`docs/proto.md`](proto.md) §9 變更記錄。

### 3.1 流程

```text
wrapper                                   engine
   │  {"id":1,"op":"hello","protocol":8,   │
   │   "client":"ht-tsf/<version>"}       │
   │ ────────────────────────────────────▶ │
   │  {"id":1,"op":"ready","protocol":8,   │
   │   "engine":"ht-engine <版本>","session":1} │
   │ ◀──────────────────────────────────── │
```

- 版本必須完全相同。`PROTOCOL_VERSION` 目前是 `8`。
- 不同版本回 `{"op":"error","code":"version_mismatch",...}` 然後關線。
- `Ready.session` 是這條連線的 session id；第一條連線是 1，舊引擎沒有這個
  欄位時預設 1。`close` 要帶自己的 id。
- v6 起每個請求帶 `id`（外殼配發、單調遞增、從 1 起），引擎在所有回應原樣
  回帶；外殼據此識別並丟棄遲到的回應，逾時不必關連線（見 §2.5）。不帶
  `id` 的舊訊框視為 0，JSON 裡不寫這個欄位。
- 沒握手時只允許 `hello`、`ping`、`health`；送 `Key`／`Snapshot`／`Commit`／
  `Shutdown` 等一律回 `not_handshaked`，訊息是 `尚未完成握手`。見 §8.4。
- `client` 是自由字串，建議 `<產品>/<版本>`，方便看日誌。
- `Ready.engine` 只供顯示與診斷，不要解析它來判斷能力。`Ready` 沒有
  `max_frame` 或 `features`；需要能力旗標時另外送 `health`。

### 3.2 版本不符怎麼辦

不要重試、不要降級、不要跳過握手。版本不符代表兩邊安裝不一致，重試一百
次也不會成功。

處理順序：

1. 顯示「輸入法元件版本不符」，附上兩邊版本。
2. 停止送按鍵，維持 pass-through，讓使用者至少能打字。
3. 重新啟動引擎一次，確認不是短暫的安裝替換。
4. 仍不符就等使用者更新，不要自動下載。

### 3.3 重試策略

| 情況 | 重試 |
|---|---|
| 版本不符 | 不重試 |
| connect 失敗 | 退避重試，見 §1.4 |
| 請求逾時／EOF | 重連並重新握手，不重送按鍵 |
| `unknown_op` | 不重試，這是 wrapper 的 bug |
| `bad_frame` | 關線重連；同一個請求不要再送 |

## 4. 按鍵對應

### 4.1 Key 的形狀

```json
{"op":"key","key":{"code":{"kind":"char","value":"ㄇ"},"text":"ㄇ","shift":false}}
{"op":"key","key":{"code":{"kind":"backspace"},"text":null,"shift":false}}
```

| 欄位 | 型別 | 說明 |
|---|---|---|
| `code` | tagged enum | `{"kind": ...}`；`char` 多一個 `value` |
| `text` | char 或 null | 這個鍵實際產生的字元；具名鍵是 `null` |
| `shift` | bool | Shift 是否按著 |
| `ctrl` | bool，可省略 | `false` 時不寫進 JSON |
| `private` | bool，可省略 | 私有組字；`false` 時不寫進 JSON，不進學習 |

**`code.value` 才是引擎真正讀的字元**。`Session::press` 對 `Char(ch)` 直接
用 `ch`，不看 `text`。`text` 請填同一個字元，避免未來語意改變時出錯。

### 4.2 KeyCode 清單

| `kind` | 意義 | 備註 |
|---|---|---|
| `char` | 可列印字元 | 值放 `value`，例如 `{"kind":"char","value":"ㄅ"}` |
| `backspace` | 退格 | |
| `enter` | 確定並提交 | 不會產生換行 |
| `escape` | 取消 | 依序關候選窗、清暫存注音、清整段組字 |
| `space` | 空白 | 注音轉換／開候選窗／選字 |
| `arrow_left` | 左 | 候選導航或移動注音游標 |
| `arrow_right` | 右 | 同上 |
| `up` | 上 | 候選導航 |
| `down` | 下 | 開候選窗並進入選取模式 |
| `home` | 移到最前 | 選取模式中跳第一項 |
| `end` | 移到最後 | 選取模式中跳最後一項 |
| `page_up` | 上一頁 | 已交還宿主，不換頁 |
| `page_down` | 下一頁 | 已交還宿主，不換頁 |
| `tab` | 補全／下一個候選 | |
| `shift_tab` | 往回換段／往回選 | 要另外把 `shift` 設 `true` |
| `delete` | 刪除 | 有候選窗時只關窗 |

沒有 `A` 到 `Z`、數字、標點的專屬鍵碼。這些一律是 `char`。

### 4.3 修飾鍵

協定只認得 `shift` 與 `ctrl`，沒有 Alt、Meta、AltGr、Caps Lock。

| 情況 | wrapper 怎麼做 |
|---|---|
| Shift | 把實際產生的字元放進 `code.value`，並設 `shift: true` |
| Caps Lock | 直接送大寫字元，`shift` 設 `false` |
| AltGr | 先用鍵盤配置解出字元，當普通 `char` 送，不要設 `ctrl` |
| Ctrl／Alt／Win 組合 | 不送引擎，直接給應用程式 |
| 死鍵 | 先組合成最終字元再送 |

Shift+Tab 有兩種表示：`{"kind":"shift_tab"}` 配 `shift:true`，或
`{"kind":"tab"}` 配 `shift:true`。兩者在不同路徑都會用到，wrapper 一律送
前者並把 `shift` 設 `true`。

`ctrl` 目前只有一個用途：`Ctrl+,` 輸出全形逗號，而且要在 `settings.json` 開啟
`features.ctrl-punctuation`（用 `ht-engine --print-settings` 確認生效值）。
其他 Ctrl 組合引擎直接忽略。

### 4.4 IME 開關

引擎沒有可用的開關請求（`mode` 目前回 `unsupported`），也沒有「目前是否啟用」的狀態。開關完全由 wrapper 管：

- 關閉時：一個按鍵都不送引擎，全部 pass-through；同時要把引擎裡殘留的
  組字收掉。
- 開啟時：依 §4.5 的規則送。
- 中英切換：權威値在引擎。單按左／右 Shift 由引擎判斷——wrapper 把 Shift
  的按下（`host` 的 `key`）與放開（`key_up`）照實送出，引擎在 `key_up`
  回覆 `english`；狀態列按鈕則送 `host` 的 `toggle`。
  wrapper 只鏡射回覆的 `english`，不再自己保存一份。重連後引擎是新的
  host frontend、模式從中文起，wrapper 要把已知模式補送一次 `toggle`。
- 全形／半形、標點樣式、Shift+Space：都是 wrapper 的 UI 決策。引擎沒有
  這些請求，Shift+Space 也不要送給引擎。

### 4.5 pass-through 決策

v8 起這一段不再是 wrapper 的規則，而是引擎的 `host` 路由（`ht-engine` 的
`host::route`，Linux 有測試）。wrapper 只要照下面送，不要自己判斷：

1. `OnTestKeyDown`：送 `{"kind":"probe","text":...}`（`HostEvent::Probe`）。
   - `action = "consume"`：吃掉這一鍵，接著送 `key`。
   - `action = "pass"`：交還宿主；若同時 `commit_first = true`（組字中的
     PageUp／PageDown、修飾鍵組合），先送一次同一個 `key` 讓引擎送出組字，
     再把原按鍵交還宿主。`commit_first` 只出現在 probe 的回覆。
2. `OnKeyDown`：送 `key`，照回覆的 `action`（`consume`＝吃掉、`pass`＝交還
   宿主）與 `committed`（要寫進文件的文字）執行。
3. `OnKeyUp`：Shift 的放開送 `key_up`（引擎用它判斷單按切換中英）；其他鍵
   沿用自己「keydown 吃掉、keyup 也吃掉」的 vk 配對，不必送 IPC。

舊 `key` op 的路由表（preedit 空送什麼、候選窗開著送什麼）已經搬進引擎的
`host::route`，wrapper 不要再抄一份：抄一份就會和引擎的設定（`idle_keys`、
`ctrl-punctuation`、`vocab`、綁定的快捷鍵）不同步。

焦點與欄位：欄位類別或焦點變化時送 `{"kind":"focus","field":...}`。被擋下的
欄位（`field = "blocked"`）只送這一個事件，不要把按鍵內容送進引擎；幽靈
（`private`）欄位照常送，引擎不學習。

### 4.6 輸入模式

引擎只有一種輸入模式：混打。注音、日文羅馬字與英數由引擎內的分段器逐段
判斷；沒有 `--mode`，也沒有純注音、純日文或純英文的啟動模式。

中英模式（english）由引擎的 host frontend 持有，回覆在 `HostFrame.english`；
wrapper 只鏡射（狀態列圖示、下一次按鍵的前置判斷），不再自己保存另一份。
切換來源有三個，全部走同一條路：狀態列按鈕送 `toggle`、單按 Shift 走
`key_up`、重連後補送一次 `toggle`。

舊 wrapper 若仍傳 `--mode`，新引擎會把它當成不認得的參數並以 exit 2
結束；啟動時請移除這個參數。舊設定檔的 `mode` 欄位仍會被讀取，只用來
決定 `start_mode`（`en` 對應開機英文），不會改變引擎的輸入模式。

## 5. 組字顯示

### 5.1 State 欄位

```json
{"op":"state","preedit":"我","cursor":1,"cursor_rune":1,
 "candidates":["我","窩"],
 "details":[
   {"reading":"ㄨㄛˇ","source":"lexicon","cost":12},
   {"reading":"ㄨㄛ","source":"lexicon","cost":15}
 ],
 "segments":[{"start":0,"end":1,"mode":"zhuyin","script":"han"}],
 "highlighted":0}
```

`cursor_rune`、`highlighted` 為 0、`suggestion`／`label` 為 `null`、
`details`／`segments` 為空時，這些欄位不會出現在 JSON 裡。上例是完整形態；
只有 `preedit`、`cursor`、`candidates` 一定存在。

| 欄位 | 說明 |
|---|---|
| `preedit` | 目前要顯示的組字字串，已經是目前高亮候選的結果 |
| `cursor` | 固定是 `preedit` 的 Unicode scalar 數，也就是結尾；只為相容而留 |
| `cursor_rune` | 核心游標的 rune 位置；值為 0 時省略 |
| `candidates` | 候選字面，順序就是顯示順序 |
| `details` | 與 `candidates` 等長同序的候選明細；空時省略 |
| `segments` | 組字片段，rune 位移；空時省略 |
| `highlighted` | 目前高亮的候選索引；0 時省略 |
| `suggestion` | Tab 會接受的補全尾綴；沒有時省略 |
| `label` | 目前高亮候選的顯示原因；沒有時省略 |
| `navigating` | 是否已進入明確的候選選取模式 |

`preedit` 可能包含注音、かな、英數、標點與 emoji。空字串代表沒有組字。

### 5.2 details

`details[i]` 描述 `candidates[i]`。這是 wrapper 唯一的假設，不要自行重排。

| 欄位 | 型別 | 說明 |
|---|---|---|
| `reading` | string | 讀音；注音為ㄅㄆㄇ，日文為平假名 |
| `source` | string | `lexicon`、`personal`、`predicted`、`literal` |
| `cost` | i32 | 路徑成本，越小越優先；不是機率，也不適合跨長度相加 |
| `learned` | bool | `source == personal` 時為 `true`；`false` 時省略 |
| `pos` | string | 詞性名稱，日文候選才有；注音候選一定沒有這個欄位 |

`cost` 只供除錯與排序說明。候選順序已由核心決定，wrapper 不要拿 `cost`
重排。

**尚未提供**：學習次數／時間／來源權重。`pos` 是 pack 裡的完整詞性名稱
（例如 `名詞,普通名詞,一般,*`），要顯示成短標籤請自己截短。

### 5.3 segments

| 欄位 | 型別 | 說明 |
|---|---|---|
| `start` | usize | 片段起點（含），rune 位移 |
| `end` | usize | 片段終點（不含），rune 位移 |
| `mode` | string | `zhuyin`、`japanese`、`english`、`mixed` |
| `script` | string | `bopomofo`、`kana`、`han`、`latin`、`digit`、`symbol`、`mixed`、`other` |

片段依序相接、不重疊，第一個 `start` 為 0，最後一個 `end` 等於 `preedit`
的 rune 長度。`mode` 沿用核心 `Mode`：純 Latin 片段屬於 `mixed` 模式，因此
會看到 `"mode":"mixed"` 配 `"script":"latin"`。片段是顯示用的著色與底線
依據，不是作答單位。

### 5.4 UTF-16 轉換

`cursor`、`cursor_rune`、`segments` 的單位是 Unicode scalar，不是 UTF-16
code unit。BMP 的漢字、注音、仮名兩者相同；emoji 這類增補平面字元在
UTF-16 佔 2 個 unit，直接拿 rune 位移當 UTF-16 位移會偏掉。

Windows 的游標 API 要 UTF-16 位移，請自己換算：

```csharp
// 回傳前 runeIndex 個 Unicode scalar 佔幾個 UTF-16 code unit
static int Utf16Offset(string text, int runeIndex) {
    int units = 0, runes = 0;
    foreach (var r in text.EnumerateRunes()) {
        if (runes == runeIndex) break;
        units += r.Utf16SequenceLength;
        runes++;
    }
    return units;
}
```

首選 `cursor_rune`，它才是核心真正的位置。`cursor` 只為舊 wrapper 相容而
保留；候選窗開著但還沒進入選取模式時，Home／End 會移動注音的游標格，此時
`cursor` 仍是結尾，`cursor_rune` 才是真實位置。

### 5.5 什麼時候清空組字區

| 事件 | 動作 |
|---|---|
| 收到 `preedit: ""` | 清空組字區，隱藏候選窗 |
| `Esc` 後 `preedit` 變空 | 清空 |
| `Committed` | 插入文字，清空組字區 |
| 連線中斷或引擎重啟 | 有組字先把 `preedit` commit 給應用程式（與失焦同一語意），再清空組字區 |
| 焦點遺失 | 送 `Esc` 直到清空，再清畫面 |
| IME 關閉 | 同焦點遺失 |

不要自己保留上一份 `preedit` 再拼接。每次 `State` 都是完整快照。

### 5.6 組字底線與顯示屬性

組字範圍要畫底線，讓使用者看得出哪一段還沒提交。Windows TSF 的實作是
`ITfDisplayAttributeProvider`：把自己註冊到 `GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER`，
再用 `ITfProperty`（`GUID_PROP_ATTRIBUTE`）把 atom 套到 composition range。

| 欄位 | 值 | 說明 |
|---|---|---|
| `lsStyle` | `TF_LS_DOT` | 虛線底線 |
| `fBoldLine` | `FALSE` | 細線 |
| `crText`／`crBk` | `TF_CT_NONE` | 沿用應用程式文字色與背景 |
| `crLine` | `COLOR_WINDOWTEXT` | 跟隨系統視窗文字色 |
| `bAttr` | `TF_ATTR_INPUT` | 語意是「尚未轉換的輸入」 |

屬性是唯讀常數，`SetAttributeInfo` 回 `E_NOTIMPL`。atom 只在同一個 TSF
用戶端內有效，每次 `Activate` 都要重新註冊；註冊或套用失敗只記 log，
不影響組字、提交與按鍵。提交或取消時先 `ITfProperty::Clear` 再
`EndComposition`，不要讓底線留在已提交的文字上。

Fcitx5、macOS 這類沒有 display attribute 的 wrapper 用同一個視覺規則自己畫
虛線。底線只覆蓋 `preedit` 的範圍，候選窗本身不畫。

### 5.7 焦點與組字

引擎不知道焦點在哪個應用程式，組字狀態是全引擎共用的。切換焦點時沒有
`FocusLost` 事件可送，`HostEvent` 目前只存在於 `ht-platform`，引擎沒有
對應的入口。

wrapper 必須在焦點離開時主動收尾，否則使用者在另一個應用程式打字會接續
上一個應用程式的組字。建議送 `Esc` 取消；如果產品政策是「切換焦點自動
確定」，就在焦點還有效時送 `Commit` 並插入文字。

### 5.8 suggestion 與 label

- `suggestion` 是 Tab 會接受的尾綴，適合用淡色接在 `preedit` 後面顯示。
  它只在候選窗關閉、且沒有已接受的補全時出現。
- `label` 描述 `highlighted` 指向的那一項。v3 已提供 `highlighted`，可以直接
  對應 `candidates[highlighted]`；候選窗沒開或索引 0 時不要硬套標籤。

## 6. 候選窗

### 6.1 顯示順序與數量

- `candidates[0]` 是引擎的第一順位，依序往後畫，不要重排、不要過濾。
- 一般轉換最多 200 項，由 `SessionConfig::max_candidates`／
  `DEFAULT_MAX_CANDIDATES` 決定（量測見 `docs/port/candidate-unify.md`）；
  `candidates` 的順序就是解碼順序，不要重排。
- 符號選單與表情／顏文字選單可能超過一頁，每頁 10 項（核心 `CANDIDATE_PAGE_SIZE`）。
- 沒有候選時 `candidates` 是空陣列，關掉候選窗。
- 協定沒有「候選窗是否開啟」的旗標。實務上就用 `candidates` 非空當作
  顯示條件。
- 在 `preedit` 空的時候按 `` ` `` 或 `=` 會開符號／表情選單，這時
  `preedit` 仍是空字串但 `candidates` 有內容。
- 要顯示讀音、來源或成本時直接讀 `details`；`details` 與 `candidates`
  等長同序。

### 6.2 navigating 的意義

`navigating` 代表使用者已經進入「明確選字」的模式，不是「候選窗有開」。

| 動作 | navigating |
|---|---|
| 打字產生候選 | `false` |
| 空白開候選窗 | `false` |
| 第一次按上／下 | `true`，高亮不動 |
| PageUp／PageDown | `false`（交還宿主） |
| 候選窗開著、尚未選取時的左右鍵 | 移動注音游標，`navigating` 仍 `false` |
| 其他情況的左右鍵 | 開窗並進選取模式 |
| 打字、選字、關窗、送出 | 回到 `false` |

wrapper 可以用它決定候選窗的視覺強調，例如 `true` 時才畫選取框。

### 6.3 翻頁與選擇怎麼送回

全部都是送 `Key`，沒有專用的候選請求。

| 使用者動作 | 送出的 Key | 引擎行為 |
|---|---|---|
| 下一項 | `down` | 第一次開窗並進選取模式，之後往下換一項 |
| 上一項 | `up` | 第一次開窗並進選取模式，之後往上換一項 |
| 第一項 | `home` | 選取模式中跳到第一項 |
| 最後一項 | `end` | 選取模式中跳到最後一項 |
| 確定高亮項 | `space` | 取高亮項，清組字 |
| 確定（Enter） | `enter` | 取高亮項並提交 |
| 補全 | `tab` | 接受 suggestion，否則換下一項 |

**選字不會直接回 `Committed`**。Space 或數字選字後，引擎只回一個空
`preedit` 的 `State`，選到的文字放在引擎內部的待提交區。wrapper 必須在
組字與候選都清空之後補送一次 `Commit`，拿回 `Committed { text }`。
細節與完整流程見 §7.2。

### 6.4 highlight 與滑鼠點選

`State.highlighted` 是目前的候選索引，0 時省略。畫高亮直接用這個值，不要
自己推。

協定沒有滑鼠事件。Windows TSF 候選窗已接滑鼠回呼，會把頁內索引送到 service
並組成 `select` 請求，但 `ht-proto` 沒有 `select` op，引擎目前回 `unknown_op`。
**狀態：部分實作**，TSF 的點選路徑還沒打通；修法是在協定加 `select` 請求，
或由外殼改送數字鍵。

核心的數字選字仍在：`select_by_digit` 會把 `1`–`9` 換成
`current_page * CANDIDATE_PAGE_SIZE + 頁內位置`，頁面大小是 9，頁碼來自
`highlighted`。只有同頁的索引可以只送數字鍵；點到別頁的項目要忽略並記 log，
等下一輪 `State` 更新，否則會選到目前頁同位置的候選。

其他 wrapper（Fcitx5、macOS）沒有滑鼠事件可用，只能照下列步驟轉成按鍵。用
`highlighted` 當目前位置 `h`，點第 `k` 項時：

1. 先送 `down` 直到 `navigating` 為 `true`；第一次只開窗不移動。
2. 再送 `(k - h + n) mod n` 次 `down`。
3. 送 `space`，再依 §7.2 補 `Commit`。

這條路徑仍會因狀態不同步而出錯；能直接送數字鍵就不要走模擬。

### 6.5 數字鍵與其他選字鍵

數字鍵只有在引擎內部的候選窗已開時才會選字。候選窗沒開時，數字會變成
字面輸入，直接進組字區。

wrapper 看不到「候選窗已開」這個狀態，所以：

- 使用者直接按 1–9 就照原樣送，不要攔截或自行選字。
- 要程式化選第 `n` 項（例如滑鼠點選），先確認候選非空、且索引在核心目前
  頁，再送對應數字鍵；換算見 §6.4。
- `Shift+Delete`／`Shift+Backspace` 在候選窗開著時是「忘記這個候選」的
  學習操作，不要對應到應用程式的刪除。核心已實作 `forget_candidate`；但引擎
  `health` 目前沒有 `vocab_keys` 旗標，TSF 會把這兩個組合降級成一般
  Delete／Backspace，實際上還不能用。**狀態：部分實作。**

## 7. 提交

### 7.1 什麼時候會收到 Committed

只有兩條路徑：

1. 送 `Key` 且 `code.kind` 是 `enter`，引擎提交後回
   `{"op":"committed","text":"..."}`。
2. 送 `{"op":"commit"}`，引擎一定回 `Committed`，文字可能是空字串。

`Committed.text` 是完整的一次提交結果，可能為空字串。收到後插入應用
程式，並清空組字區。不要再送 `clear_preedit` 給引擎，引擎已經清了。

### 7.2 選字後的補提交

Space 或數字選字時，引擎把結果放進待提交區並清空組字，但回應是 `State`，
不是 `Committed`。如果 wrapper 就這樣等下一個按鍵，會有兩個問題：

- 選到的字沒有插入應用程式。
- 下一個 `Enter` 會用新的組字覆蓋待提交區，先前的選字消失。

必要的 wrapper 流程：

```text
送出 Key
  │
  ├─ 收到 Committed ──▶ 插入文字，結束
  │
  └─ 收到 State
        │
        ├─ preedit 非空 ──▶ 更新畫面，結束
        │
        ├─ preedit 空、candidates 非空 ──▶ 更新候選窗，結束
        │
        └─ 兩者都空，而上一個 State 不是這個狀態
              │
              └─▶ 送 {"op":"commit"}
                    ├─ Committed.text 非空 ──▶ 插入文字
                    └─ Committed.text 空   ──▶ 忽略，這是 Esc 或一般清空
```

條件要看 `preedit` 與 `candidates` 兩個欄位。符號或表情選單可以在
`preedit` 空的時候選字，只看 `preedit` 會漏掉這一種。

補送的 `Commit` 要在處理下一個使用者按鍵之前完成。wrapper 本來就該序列化
請求，這一點自然成立。

`Esc` 也會讓 `preedit` 變空，所以補 `Commit` 可能拿到空字串；也可能拿到
先前 Space 選取、尚未取走的文字。空字串直接忽略。

這是目前協定的缺口，不是 wrapper 的錯。§12 有建議的修正。

### 7.3 Enter 與換行

- `preedit` 非空時，Enter 被引擎吃掉並回 `Committed`，應用程式不會收到
  換行。這是注音與日文的預期行為。
- `preedit` 空時，wrapper 必須把 Enter 傳給應用程式，不要送引擎。
- 引擎的 Enter 只提交組字，不產生換行；英文直出由外殼處理，不會送進
  引擎的組字區。

### 7.4 Undo 的責任

協定沒有 undo、沒有 `forget`、沒有「取消上一次提交」。`Session::undo_learning`
與 `Session::forget_word` 已在核心實作，但沒有對應的 `Request`，**未實作**。
個人化的 rollback window 只在核心內部生效，不會透過協定撤銷已提交的文字。
唯一相關的請求是 `reset_personal`，它清空全部學習紀錄，不是單筆 undo。

- 使用者按 Ctrl+Z 時，wrapper 直接把鍵送給應用程式，讓應用程式自己的
  undo 處理。
- wrapper 不要嘗試「再送一次 Backspace」來模擬 undo，提交後的文字已經
  不屬於引擎。

### 7.5 空提交

`{"op":"commit"}` 在沒有組字時回 `{"op":"committed","text":""}`。這是合法
回應，不要當錯誤，也不要插入空字串以外的東西。

## 8. 錯誤處理

### 8.1 ErrorCode

| code | 意義 | wrapper 處置 |
|---|---|---|
| `version_mismatch` | 握手版本不同 | 不重試；顯示版本不符；引擎已關線 |
| `bad_frame` | JSON 解不開、欄位錯、長度 0、資料截斷 | 關線重連；檢查 wrapper 的序列化 |
| `frame_too_large` | 超過 `--max-frame` | 關線重連；確認兩邊上限一致 |
| `unknown_op` | 不認得的 `op` | 不關線；修正 wrapper，不要重試 |
| `unsupported` | 引擎認得這個 op，但尚未實作 | 不關線；改走已實作的請求 |
| `internal` | 引擎內部不一致 | 仍發生就當 bug 記錄 |
| `not_handshaked` | 這條連線尚未完成握手 | 重新握手一次；不要當引擎故障重啟 |
| `ownership` | session 不存在，或不屬於這條連線 | 丟掉記住的 session id，下一次按鍵重新握手 |

`bad_frame` 與 `frame_too_large` 發生後，引擎回完 `Error` 就關線，因為資料
流已經不可信。`unknown_op` 不會關線，可以繼續用同一條連線。

常見的 `bad_frame` 來源：

- KeyCode 拼錯，例如 `pageup` 而不是 `page_up`。
- 把 `text` 寫成字串而不是單一字元，或漏了 `shift`。
- 長度前綴用了大端，或算了字元數而不是 bytes。
- Windows 上 pipe 被文字模式轉換，JSON 裡多了 `\r`。

### 8.2 連線中斷

EOF、`ECONNRESET`、`EPIPE` 都當引擎消失：

1. 有組字先把 `preedit` commit 給應用程式（v7：與失焦同一語意，引擎不再
   重建組字），再清組字與候選。
2. 丟棄手上的按鍵與未完成請求。
3. 依 §1.4 重啟或重連。
4. 重連後重新握手，用 `Snapshot` 取得空白狀態。

不要假設斷線前的 `State` 還有效。重連是新 session，組字一定從空白開始。
已提交的左文與學習資料留在引擎記憶體裡，但那不影響畫面。

### 8.3 逾時

引擎不會回「忙線中」。請求沒有回應就是卡住。關線、重啟，不要在同一條
連線上排隊等第二個請求。

Jinen 在互動路徑有 60 ms 逾時（批次 180 ms），會自動回退統計結果；注音選字的 ORT 版有
100 ms 逾時中止，candle Q8_0 版沒有可中止的 watchdog，只能由呼叫端退回
統計排序。wrapper 的 500 ms 是保險，不是常態。

### 8.4 Shutdown 與安全

- `Shutdown` 會設全行程結束旗標，回完最後一個回應就結束，退出碼 0。
- 實作在關線前回一個 `State`；`docs/proto.md` 已同步成這個行為。wrapper 可以
  讀完再關線，也可以送完直接關線並等子行程結束。
- 未完成 `hello` 的連線只能送 `hello`、`ping`、`health`；`shutdown`、
  `drain`、`reset_personal`、`apply_settings` 一律回 `not_handshaked`（訊息
  「尚未完成握手」）並寫 log。
- socket 沒有認證，也沒有 ACL；**Linux peer 驗證仍未實作**（見 §2.3 的 TODO）。
  Linux 的 abstract socket 沒有檔案節點，目錄權限管不到它，知道名稱的行程
  都連得上；macOS／其他 Unix 的 `/tmp/` socket 檔受檔案權限限制，請放在
  只有本人能進入的目錄。pipe 的自訂 SDDL 授權目前使用者與兩個 AppContainer
  SID，沒有 `PIPE_REJECT_REMOTE_CLIENTS`。
- 殘餘風險：同使用者與其沙箱程式都能連 pipe。握手閘只擋「未 hello 的破壞性
  op」，不是身分驗證；完成 hello 後仍可送 `reset_personal`／`shutdown`。

### 8.5 日誌

引擎用 `env_logger`，預設層級 `warn`，全部寫 stderr。wrapper 應該把
stderr 接到自己的日誌檔，並在回報問題時附上。不要讓 stderr 混進協定的
stdout。

## 9. 效能期望

### 9.1 預算

| 項目 | 目標 | 來源 |
|---|---|---|
| 一般按鍵往返，不含模型 | < 5 ms | `docs/proto.md` §6 |
| 神經模型觸發 | p50 < 60 ms、互動硬上限 60 ms（批次 180 ms） | 同上 |
| Jinen 互動逾時 | 60 ms；批次 180 ms；逾時回退統計結果 | `session/neural.rs` |
| 注音選字 ORT 逾時 | 100 ms，逾時回退統計排序 | `zh/select.rs` 的 `DEFAULT_TIMEOUT_MS` |

互動路徑的 60 ms 是 Jinen 的實際上限，批次才用 180 ms。注音選字的 candle Q8_0 版沒有可中止
的 watchdog，只有呼叫端在失敗時退回統計排序。

### 9.2 實測數字

| 情境 | 數字 | 來源 |
|---|---|---|
| 日文解碼 p50（統計） | 3.072 ms（`modern-500`） | `docs/port/neural.md` |
| 日文預設（Jinen 門檻）p50 | 11.4 ms（`modern-500`）、19.7 ms（`hard-cases`） | `docs/port/neural.md` |
| 注音選字模型，candle Q8_0 | 推論 p50 9.36 ms、p95 15.0–17.5 ms | `docs/models.md` |
| 注音選字模型，ORT fp32 | 推論 p50 11.8–12.6 ms | git 歷史（2026-11） |
| 第一次推論 | p50 48.45 ms、p95 69.67 ms | git 歷史（2026-11） |
| 暖機後 | p50 12.12 ms、p95 19.76 ms | git 歷史（2026-11） |

這些是引擎內部的推論與解碼數字，不是端到端 IPC。repo 沒有「行程＋pipe
＋JSON」的往返量測。5 ms 的預算要用在沒有模型的一般按鍵上。

### 9.3 wrapper 的實作建議

- 按鍵處理保持同步：送 `Key`、等 `State`、一次更新畫面。不要先樂觀更新
  `preedit` 再對帳，會閃爍。
- 不要在 wrapper 端 debounce。引擎沒有取消機制，送出去的按鍵一定會被
  處理。
- 第一個按鍵會碰上模型的第一次推論，實測首次 p50 約 48 ms。這段時間畫面
  可以先顯示原始按鍵，或顯示「轉換中」，但不要丟鍵。
- 請求逾時設 500 ms；超過就當引擎卡住。使用者的體感上限比 60 ms 更嚴格，
  所以真的卡住時要盡快重啟，不要等。
- 候選窗更新頻率就是按鍵頻率，不需要額外節流。

## 10. client crate

`ht-transport` 是跨平台的 local socket client：Windows 走 named pipe，Unix 走
AF_UNIX（Linux 是 abstract namespace、macOS／其他 unix 是 `/tmp/` 路徑）。
它只依賴 `ht-proto`，訊框與版本常數沿用同一份實作。
Linux／macOS adapter 尚未實作，未來分別用 `ht-fcitx5`、`ht-ibus`、`ht-macos`。

### 10.1 介面

| 項目 | 簽章 | 說明 |
|---|---|---|
| `Client::connect` | `(name, client_name, timeout) -> Result<Self, Error>` | `Client<LocalSocket>`；`name` 與引擎的 `--socket` 相同；Windows 連 `\\.\pipe\<name>`，Unix 走 abstract namespace／`/tmp/` 路徑，連上後握手 |
| `Client::connect_with_retry` | `(name, client_name, timeout, attempts, backoff) -> Result<Self, Error>` | 啟動階段重連；`attempts` 為 0 視同 1 次 |
| `Client::handshake` | `(stream, client_name, timeout) -> Result<Self, Error>` | 任意 `Read + Write` 串流；需 `Send + 'static` |
| `Client::request` | `(&mut self, &Request, timeout) -> Result<Response, Error>` | 送一個請求等一個回應 |
| `Client::is_closed` | `(&self) -> bool` | 送出 `Shutdown` 或讀到 EOF 後為真 |
| `LocalSocket::connect` | `(name, wait) -> Result<Self, Error>` | named pipe 或 AF_UNIX 傳輸（Linux abstract namespace、macOS／其他 unix `/tmp/` 路徑） |
| `Error` | `Io`、`Protocol`、`VersionMismatch`、`Timeout`、`Unsupported`、`BadFrame` | 呼叫端依類型處理 |

### 10.2 用法

```rust
use std::time::Duration;
use ht_proto::{Request, Response};
use ht_transport::Client;

let mut client = Client::connect_with_retry(
    "ht-engine",
    "ht-tsf/<version>",
    Duration::from_secs(1),
    5,
    Duration::from_millis(500),
)?;

let response = client.request(
    &Request::Snapshot,
    Duration::from_millis(500),
)?;
if let Response::State(state) = response {
    // 更新組字與候選
}
```

### 10.3 逾時與重連

**request 逾時後連線不可信**：管線裡可能還有半個回應，下一個請求會讀到
上一個請求的尾巴。client 會把狀態標成 `Unusable`，之後的呼叫直接回
`Error::Timeout`，不再碰串流；呼叫端必須重新建立 client。這也讓「重送
`Key` 造成重複輸入」不可能發生。

- `connect_with_retry` 只在啟動階段使用，每次失敗後固定等 `backoff`。
- 已連線後斷線不自動重送請求；要不要重連由 wrapper 決定。
- 版本不符不重試其他版本：兩邊版本必須相同。
- 握手一律送 `ht_proto::PROTOCOL_VERSION`，沒有寫死數字。

### 10.4 平台狀態

| crate | 狀態 | 傳輸 |
|---|---|---|
| `ht-transport` | 實作完成 | Windows named pipe、AF_UNIX（`LocalSocket`；Linux abstract namespace、macOS／其他 unix `/tmp/` 路徑） |

`ht-transport` 的 `LocalSocket` 用 `interprocess` 的 `GenericNamespaced`：
Windows 是 named pipe，Linux 是 abstract namespace，macOS／其他 unix 是
`/tmp/` 路徑。Linux／macOS adapter 尚未實作；未來用 `ht-fcitx5`／
`ht-ibus`／`ht-macos`，不建 `ht-linux`／`ht-mac` 空殼。

## 11. 已知限制

以下都是目前 v8 的真實限制，不是設定問題。

1. **沒有學習次數與來源權重**。`details` 有讀音、來源、成本、`learned` 與
   `pos`，但沒有次數、時間或來源權重。
2. **協定沒有滑鼠事件**。TSF 候選窗有滑鼠回呼，但 `select` op 還沒進
   `ht-proto`，點選目前回 `unknown_op`；其他 wrapper 仍要自己把點選與滾輪
   轉成 `Key`。
3. **沒有候選窗開關旗標**。只能用 `candidates` 是否為空推測。
4. **沒有選字即時提交**。Space／數字選字後要補一次 `Commit`，見 §7.2。
5. **沒有主動通知**。學習完成、模型狀態、候選變更都不會推送。
6. **一條連線內序列處理**。多條連線已可並行，每個 session 各自隔離；跨應用
   程式共用時仍要由 wrapper 處理焦點與收尾。
7. **設定改檔已可熱重載**。引擎每秒 stat `settings.json`，成功套用後
   `settings_revision` +1；`apply_settings` 會立刻走同一條路徑並回新的
   `Health`。舊引擎沒有這個欄位時，wrapper 仍可依啟動時的設定運作。
8. **中英模式由外殼保存**。引擎沒有執行期 `Toggle`；切換語言仍須重啟引擎。
9. **`undo_learning`／`forget_word` 沒有協定入口**。核心方法已實作，但
   wrapper 只能送 `reset_personal` 清空全部學習，不能單筆 undo。
10. **引擎沒有 `--mode`**。核心只剩混打；英文直出與中英切換由外殼處理。
11. **右文脈沒進 Jinen**。`max_context_chars.right` 欄位存在，但 prompt
    只送左文脈。
12. **引擎、CLI 與設定程式只建 x64**。TSF DLL 有 x64 與 x86 兩份，共用同一個
    CLSID；引擎是獨立行程，32 位元程式仍連得到。安裝器是 Inno Setup；
    setup.exe 的簽章取決於建置時有沒有提供憑證。

## 12. 待補

以下是寫 wrapper 時發現的協定缺口。這輪只寫文件，沒有改協定。

| # | 缺口 | 影響 | 建議 |
|---|---|---|---|
| 1 | 選字後回 `State` 而不是 `Committed` | 必須補送 `Commit`，否則掉字 | Space／數字選字直接回 `Committed`，或加 `pending: true` |
| 2 | 沒有候選窗開關旗標 | 數字鍵與 Space 的語意無法預測 | 加 `candidate_window: bool` |
| 3 | ~~沒有「這個鍵被吃掉」的回應~~ | 已修（v5）：`State` 一律帶明確 `handled`，不再靠 `preedit` 猜 | — |
| 4 | ~~`Shutdown` 不檢查握手~~ | 已修：未 hello 只允許 `hello`／`ping`／`health` | 仍需 Linux peer 驗證，見 §2.3 |
| 5 | 沒有學習次數與來源權重 | 候選窗無法顯示「常用」或信心 | 後續版本加欄位，保持舊 wrapper 可解析 |
| 6 | `Ready` 沒有通告 `max_frame` 與完整能力 | wrapper 只能猜；能力要另外送 `health` | 加 `max_frame`，`features` 可先沿用 `HealthInfo.capabilities` |
| 7 | ~~`Toggle` 只能在目前語言與 En 間切換~~ | 已移除 `Toggle`；中英模式由外殼保存 | 不需要再加 `set_mode` |
| 8 | ~~`apply_settings` 只收下設定，沒有套用~~ | 已修：引擎熱重載並可立即 `apply_settings` | 舊引擎仍要重啟；wrapper 可看 `settings_revision` |
| 9 | 沒有 undo／forget 請求 | 無法撤銷單筆學習或提交 | 加 `undo`／`forget` |
| 10 | 沒有焦點事件 | 共用引擎時組字會跨應用程式殘留 | 加 `focus_lost`，或由 wrapper 保證送 Esc |
| 11 | 沒有滑鼠事件，也沒有 `select` op | TSF 點選回 `unknown_op`，其他 wrapper 只能轉鍵 | 加指標事件或 `select` 請求 |

第 1、2 項對 wrapper 的影響最大。在這兩項補上之前，候選窗只能做
「顯示字串、上下鍵選、Space 確定、再補 Commit」這一條最保守的路徑。

## 附錄 A：最小往返

以下流程和 `crates/ht-engine/tests/stdio.rs` 的整合測試一致（測試送不帶
`id` 的裸請求），用 `--allow-empty-data` 就能重現；範例顯示 v6 起外殼實際
送的 `id` 信封形狀。

```text
→ [len]"{"id":1,"op":"hello","protocol":8,"client":"ht-tsf/<version>"}"
← [len]"{"id":1,"op":"ready","protocol":8,"engine":"ht-engine <version>","session":1}"

→ [len]"{"id":2,"op":"key","key":{"code":{"kind":"char","value":"ㄇ"},"text":"ㄇ","shift":false}}"
← [len]"{"id":2,"op":"state","preedit":"ㄇ","cursor":1,"candidates":[],"cursor_rune":1}"

→ [len]"{"id":3,"op":"key","key":{"code":{"kind":"char","value":"ㄚ"},"text":"ㄚ","shift":false}}"
← [len]"{"id":3,"op":"state","preedit":"ㄇㄚ","cursor":2,"candidates":[],"cursor_rune":2}"

→ [len]"{"id":4,"op":"snapshot"}"
← [len]"{"id":4,"op":"state","preedit":"ㄇㄚ","cursor":2,"candidates":[],"cursor_rune":2}"

→ [len]"{"id":5,"op":"key","key":{"code":{"kind":"backspace"},"text":null,"shift":false}}"
← [len]"{"id":5,"op":"state","preedit":"ㄇ","cursor":1,"candidates":[],"cursor_rune":1}"

→ [len]"{"id":6,"op":"commit"}"
← [len]"{"id":6,"op":"committed","text":"ㄇ"}"

→ [len]"{"id":7,"op":"snapshot"}"
← [len]"{"id":7,"op":"state","preedit":"","cursor":0,"candidates":[]}"

→ [len]"{"id":8,"op":"shutdown"}"
← [len]"{"id":8,"op":"state","preedit":"","cursor":0,"candidates":[]}"
   （引擎回完 State 後結束）
```

有載入注音資料時，依序送 `j`、`i`、`3`，`candidates[0]` 會是 `我`；
再送 `Commit` 會拿到 `{"op":"committed","text":"我"}`。這是
`crates/ht-engine/tests/engine_data.rs` 驗證過的行為。要拿到兩個以上候選
與 Space 選字，需要實際詞典資料，流程見 §6.3 與 §7.2。

`[len]` 是 4 bytes 小端，值是後面 JSON 的 byte 數。上面的 JSON 為了可讀
才換行，實際傳送是一整段。

## 附錄 B：程式對照

| 主題 | 檔案 |
|---|---|
| 請求／回應型別、版本常數 | `crates/ht-proto/src/lib.rs` |
| 訊框編解碼、上限 | `crates/ht-proto/src/frame.rs` |
| 讀寫完整訊息 | `crates/ht-proto/src/message.rs` |
| 引擎命令列、傳輸 | `crates/ht-engine/src/main.rs` |
| Windows named pipe server | `crates/ht-engine/src/pipe_listener.rs` |
| 握手、請求分派、連線迴圈 | `crates/ht-engine/src/lib.rs` |
| 資料載入與模型安裝 | `crates/ht-engine/src/loader.rs` |
| 按鍵型別 | `crates/ht-core/src/key.rs` |
| 按鍵行為、候選、提交 | `crates/ht-core/src/session/core.rs`、`session/mod.rs` |
| 快照欄位 | `crates/ht-core/src/output/mod.rs` |
| 注音選字模型與逾時 | `crates/ht-core/src/zh/select.rs` |
| Jinen 神經轉換與驗證 | `crates/ht-core/src/session/neural.rs` |
| wrapper client（跨平台） | `crates/ht-transport/src/lib.rs`、`pipe_name.rs`、`transport.rs`、`worker.rs` |
| stdio 整合測試 | `crates/ht-engine/tests/stdio.rs` |
| socket 整合測試 | `crates/ht-engine/tests/socket.rs` |
| 未來的行程內契約 | `crates/ht-platform/src/host.rs`，引擎尚未依賴它 |
