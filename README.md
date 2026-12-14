# HachiType

Windows 優先的輸入法，核心全部以 Rust 實作，平台整合由獨立 wrapper 完成。

M0–M4 完成：注音 golden 由 `ht-cli eval zh-golden` 驗收、模糊音 919 題、日文統計與
Jinen 神經轉換、Mixed 6 個回歸案例、注音選字模型與個人化都已接線。M5 的引擎端與 Windows
TSF 前端完成，x64 的 Inno Setup `setup.exe` 可安裝；M6 的設定程式與安裝器完成，
更新器不做。逐項現況見
[`docs/status.md`](docs/status.md)。

安裝與反安裝步驟見 [`docs/install.md`](docs/install.md)，版本與發佈流程見
[`docs/release.md`](docs/release.md)。

## 現在的能力與限制

| 能力 | 現況 |
|---|---|
| 注音（大千鍵盤） | 聲調選填、候選翻頁、Tab 補全、簡繁轉換、Ctrl＋標點、mixed ASCII 推斷；golden 由 `ht-cli eval zh-golden` 驗收，CI 有 gate |
| 模糊音 | 固定全開（`z-zh`、`c-ch`、`s-sh`、`en-eng`）；題庫 `fuzzy-input` 全集（非 holdout，含調參看過的題目）919 題 top-1 16.4%，其中注音 319 題 44.5%；Linux release 量測 |
| 注音選字模型 | candle Q8_0，35.5 MB（35,515,136 bytes）、推論 p50 9.36 ms（Linux release、開發機量測，非 CI 門檻）、逐對排序一致 99.51%（與 fp32 參考的排序一致率，非正確率）；golden 由 `ht-cli eval zh-golden` 驗收，CI 有 gate |
| 日文（羅馬字→かな→漢字） | Mozc pack v2 與 context ID 矩陣；預設 Jinen small 門檻混合，題庫 `modern-500` 全集（非 holdout）`auto` 92.2%、`quality` 93.6%（GB10、release、8 threads、small Q5_K_M 量測，見 `docs/port/neural.md`） |
| 日文神經轉換 | Jinen v2 small Q4_K_M；`auto` 只在成本差與候選數達門檻時呼叫；逐鍵前綴拼不出詞就保留かな，互動等待上限 60 ms，逾時回退統計結果 |
| Mixed 路由 | 注音／日文／英文分段、英文直通與前綴補完；`eval mixed` 6 個回歸案例全過（案例數小，只證明這些情境不退步，不宣稱泛化正確率） |
| 個人化 | rollback window、弱負向訊號、最短觸發長度；機制在 `ht-core`，資料可寫成 `personal.json` |
| 引擎行程 | stdio、Unix domain socket、Windows named pipe；`--supervise` 提供單一實例與崩潰重啟 |
| Windows TSF | x64 `setup.exe` 安裝「HachiType」：組字、候選窗、滑鼠點選、虛線底線、`Win+Space` |
| 設定程式 | `ht-settings-ui`（GPUI Kit）讀寫 `settings.json`，引擎每秒 stat 熱重載 |
| client crate | `ht-transport` 已支援 Windows named pipe 與 Unix domain socket |
| 平台 wrapper | Windows TSF 完成（x64）；Linux／macOS adapter 尚未實作，未來用 `ht-fcitx5`／`ht-ibus`／`ht-macos` |


## Crate

| Crate | 內容 |
|---|---|
| `ht-core` | 鍵序列、注音音節與鍵盤、候選詞格與解碼、注音解碼、日文輸入與解碼、Mixed 路由、session、神經 runtime、輸出 |
| `ht-data` | 日文 `HTJADIC` pack v1／v2 與注音 `lexicon.bin`／`lm.bin` 的讀取（mmap＋開檔持鎖，DATA-5）、manifest 驗證 |
| `ht-infer` | 共用推論 primitive：錯誤型別、量化矩陣乘法、GGUF 載入與張量 helper |
| `ht-ja` | 日文模型：Jinen、SentencePiece tokenizer 與模型 manifest |
| `ht-modelgen` | 建置期轉檔：ONNX → fp32 safetensors → GGUF 量化；不進推論 runtime |
| `ht-zh` | 中文注音選字模型（Q8_0）的 forward 與權重載入 |
| `ht-proto` | 引擎與 wrapper 的 v7 訊框、請求／回應、版本握手、候選明細 |
| `ht-platform` | 出貨執行檔共用 panic hook |
| `ht-engine` | 引擎行程，載入資料、模型與 `settings.json`，處理協定並把按鍵交給 `ht-core::Session`；`--supervise` 常駐 |
| `ht-engine-launcher` | 登入自動啟動的無視窗啟動器，轉交命令列給 `ht-engine.exe` |
| `ht-eval` | 題庫讀取、top-1／top-10／邊界／延遲指標、`Report` 與 gate |
| `ht-testdata` | 測試資料定位（`HT_TESTDATA`、`require_data!`） |
| `ht-cli` | `eval`、`convert`、`bench`、`bench-perf`、`tokenize ja`、`data` 是出貨 bin；`ja-eval`、`jinen-eval`、`jinen-gate`、`ja-cost`、`zh-calibrate`、`zh-lexmerge`、`candle-zh-check`、`settle-eval` 是 dev 工具（`--features dev` 才建） |
| `ht-jadic` | Mozc `dictionary_oss` 匯入，產出 pack v2 與 manifest；`ht-jadic` bin 是 dev 工具（`--features dev` 才建） |
| `ht-englishpack` | 英文詞表建置與打包；`ht-englishpack` bin 是 dev 工具（`--features dev` 才建） |
| `ht-settings` | 設定與模型包的資料模型、驗證、原子寫檔 |
| `ht-settings-ui` | GPUI Kit 設定程式，讀寫 `settings.json` |
| `ht-transport` | wrapper 端 client：named pipe 傳輸、握手、逾時與重連、pipe 名稱解析 |
| `ht-tsf` | Windows TSF 文字服務本體（rlib）：組字、候選窗、顯示屬性與按鍵 |
| `ht-tsf-dll` | `ht_tsf.dll` 的 COM 外殼（只產 cdylib：`DllGetClassObject`／`DllCanUnloadNow`／註冊與反註冊） |
| `ht-tsf-register` | 共用的 COM／TSF 註冊常式 |
| `ht-tsf-smoke` | 免管理員的 TSF 註冊與載入冒煙測試 |


評測指標以 top-1／top-10 為主：TSF 候選窗預設 10 列 × 1 欄（`DEFAULT_ROWS = 10`），
所以使用者開窗第一頁的命中率就是 top-10。top-5 保留為歷史相容欄位，不再作為 gate 門檻。

## 建置

```sh
cargo build --workspace
cargo check --workspace --all-targets
```

Windows 安裝包（`ht_tsf.dll`、`ht-tsf-x86.dll` 與 5 支出貨 exe）由
`installer/build.ps1` 建置：x64 那一次 cargo 呼叫同時建出 5 支 exe 與 `ht-tsf-dll`
的 cdylib（`--bin` 挑 exe、`--lib` 挑 DLL），i686 的 DLL 另一次。

模型推論使用 candle，只讀模型目錄的量化權重（`model.gguf`／`model.q8_0.gguf`），
不需要外部動態庫；fp32 轉檔只在建置期（`ht-modelgen`）使用。

## 快速開始

```sh
# 啟動引擎（Unix domain socket；--supervise 常駐並自動重啟）
cargo run -p ht-engine --release -- --data <資料根> --socket /tmp/ht-engine.sock

# Windows：同一個參數走 named pipe；沒給 --socket 時用 hachitype-<SID 尾段>
cargo run -p ht-engine --release -- --data <資料根> --supervise
```

## 安裝（Windows）

下載 `hachitype-<version>-x64-setup.exe` 後雙擊，步驟與反安裝見
[`docs/install.md`](docs/install.md)。安裝後用 `Win+Space` 選「HachiType」，
設定用開始功能表的「HachiType 設定」。未簽章警告與其他限制見
[`docs/release.md`](docs/release.md)。

## 跑評測

```sh
# 注音 golden（43 例）
cargo run -p ht-cli --release -- eval zh-golden

# 日文題庫（預設 --neural auto；quality 提高覆蓋、off 回到統計）
cargo run -p ht-cli --release -- eval ja --corpus modern-500
cargo run -p ht-cli --release -- eval ja --corpus hard-cases --neural quality
cargo run -p ht-cli --release -- eval ja --corpus modern-500 --neural off

# 模糊輸入與 Mixed
cargo run -p ht-cli --release -- eval fuzzy
cargo run -p ht-cli --release -- eval mixed

# 單句轉換
cargo run -p ht-cli --release -- convert "わたしはほんをよむ。"

# 改讀真實注音資料包（預設仍是凍結 TSV）
cargo run -p ht-cli --release -- convert "ㄨㄛˇ ㄞˋ" --data <資料根>/build-zh-bigram
```

golden 題庫（注音 43 例與 mixed 6 個回歸案例）已進版控，放在 `testdata/golden/`，`eval zh-golden`
預設讀這一份。其餘題庫與詞典不在 git 內，預設讀 repo 的兄弟目錄 `hachitype-data`
（由 git 的共同目錄推出，worktree 也指到主 repo 的兄弟目錄）；可用 `HT_TESTDATA` 或
`--testdata` 改路徑。日文 pack 的解析順序是 `--pack` →
`HT_JA_PACK` → `packs/ja-lexicon-mozc-v2.pack` → v1 pack。Jinen 模型路徑可用
`HT_JINEN_GGUF`、`HT_JINEN_TOKENIZER` 覆寫，`HT_JINEN=off` 關閉。

## 產生日文詞典

```sh
cargo run -p ht-jadic --release --features dev -- import \
  --mozc <資料根>/mozc-3.35.6354 \
  --out <資料根>/packs
```

輸出 `ja-lexicon-mozc-v2.pack` 與 `.manifest.json`。目前實測為 1,220,427 筆
詞條、983,412 個 surfaces、2,672 個 context。出貨版就是這條路徑從
`mozc-3.35.6354/` 重建的 `HTJADIC` pack：85,508,727 bytes、檔案 SHA-256
`f5ab81b01036cf884450b07ecfc36454ed27e4d5d4f31c6653b0eb558ba814b6`
（payload `584f43fc…`），manifest 4,479 bytes；核對用
`ht-cli data verify <資料根>`，帳本條目見 [`legal/README.md`](legal/README.md)。

## 測試

```sh
cargo nextest run --workspace     # 單元＋整合
cargo test --workspace --doc      # nextest 不跑 doctest
```

需要外部資料的測試用 `ht_testdata::require_data!`。golden 題庫在 repo 的
`testdata/golden/`，用 `ht_testdata::require_golden!` 讀，不需要 `HT_TESTDATA`。
本機未設 `HT_REQUIRE_DATA` 時，缺資料會印 `SKIP：` 並跳過；CI 設
`HT_REQUIRE_DATA=1`，缺資料直接失敗。
`ht-cli eval zh-golden` 未達 43/43 或案例數不是 43 時會非零 exit，CI 有這一步。
比對範圍：逐步全比（步數、preedit、游標、候選順序與內容）加 commit 串接；
expected 是前身快照，13 個案例已於 EVAL-2 依現行刻意行為重 bless 並逐案記
理由（見 `testdata/golden/zh/README.md`）。現行候選順序另有測試鎖住。
開發期間的內圈用 `scripts/test-plan.sh --run`（只跑受影響範圍），
細節見 [`docs/port/testing.md`](docs/port/testing.md) 與
[`docs/blaze.md`](docs/blaze.md)。

## 資料

資料根目錄的預期內容（全部不進 git；golden 例外，見 `testdata/golden/`）：

```text
<資料根>/
  ht-testdata/      凍結題庫：ja、fuzzy、eval（golden 已進 repo）
  build-zh/         注音詞典 lexicon.bin（21,789,146 bytes）與 lm.bin
  build-zh-bigram/  加上新酷音 bigram 的版本（lm.bin 60,423,865 bytes）
  packs/            日文 pack v2 與 manifest
  mozc-3.35.6354/   Mozc OSS dictionary_oss
  opencc/           OpenCC 1.4.2 的 tw2s 字典
  models/           zh-select（Q8_0 35.5 MB）、Jinen small、tokenizer
  english/、ja-src/ 英文詞表與日文 curated 來源
```

取得方式（資料包不進 git，`<資料根>` 是你自己的目錄，預設找 repo 的兄弟
目錄 `hachitype-data`，可用 `HT_TESTDATA`／`HT_DATA` 改）：

- 題庫與注音資料：來自前身 `0c-ime` 的 release／testdata；golden 與 CC0
  評測子集已進 repo（`testdata/golden/`、`testdata/eval/bopomola/`），
  其餘題庫只在本機資料根。
- 日文詞典：Mozc 上游 `dictionary_oss` 3.35.6354 放進 `<資料根>/mozc-3.35.6354/`
  後用 `ht-jadic import` 重建（指令見上「產生日文詞典」），產出 `HTJADIC`
  pack v2 與 manifest；出貨版已用這條路徑重建，大小與 SHA-256 記在上一節。
  舊 `0CJADIC` pack 會被明確拒絕，照同一條指令重建即可；注音 LM 與 shadow
  資料包的配方另見 [`docs/lm-rebuild.md`](docs/lm-rebuild.md)。
- 注音 bigram：`scripts/fetch_chewing_bigram.sh`（固定 commit 並驗 SHA-256）。
- 模型：Hugging Face 下載後記下 revision 與 SHA-256（見 `docs/models.md`）。
- 每個檔案都要能對回大小與雜湊；`ht-cli data verify <資料根>` 可驗證。

本頁的評測數字都標明題庫與量測環境；未標 holdout 者是全集／調參集數字，
不是盲測。BopoMola holdout 的歷史數字（74.0%）已用於調參觀察、非盲測，
且 2026-12-14 切分改用 splitmix64 重切後與舊切分不可直接比較，bench
重跑待完整評測根（BLOCKED，見 `scripts/eval/README.md`）。

## 文件

- [`docs/README.md`](docs/README.md)：整份文件的索引。
- [`docs/status.md`](docs/status.md)：目前版本、已接上的路徑與未完成項目。
- [`docs/install.md`](docs/install.md)：setup.exe 安裝、升級、反安裝、檔案位置與已知限制。
- [`docs/release.md`](docs/release.md)：版本規則、發佈流程、資料包與 release 檢查清單。
- [`docs/CHANGELOG.md`](docs/CHANGELOG.md)：使用者看得到的變更，release 說明取自這裡。
- [`docs/proto.md`](docs/proto.md)：v7 協定規格（凍結）。
- [`docs/wrapper.md`](docs/wrapper.md)：wrapper 作者規格，接引擎不用讀 Rust。
- [`docs/models.md`](docs/models.md)：模型來源、授權、雜湊與散布規則。
- [`docs/architecture.md`](docs/architecture.md)：核心、引擎與 wrapper 的邊界。
- [`docs/port/`](docs/port/)：行為、資料、設定、平台與工具參考。
- [`docs/history.md`](docs/history.md)：為什麼重寫、已定的決策與被否決的路線。

## 致謝

`HachiType` 是獨立實作。除下列明確標示的資料、模型、前身專案的程式移植，以及
BopoMola `tools/evalstats.py` 的衍生程式（`scripts/eval/stats.py`，Apache-2.0，已修改）
之外，其餘程式碼沒有複製自其他專案；專案名稱與行為描述只作為介面與行為的參考。逐項
授權、修改標示與待確認事項見 [`legal/THIRD-PARTY-NOTICES.md`](legal/THIRD-PARTY-NOTICES.md)
第 17～20 節。

- **[0c-ime](https://github.com/0c-biggo/0c-ime)**（AGPL-3.0，同一著作權人）：本專案的
  前身。核心行為、注音與日文題庫、資料流程由它帶入；`ht-tsf` 的 service、候選窗、
  edit、uielement、keys、session、IPC、privacy、langbar、DLL 註冊等模組**起始自**它的
  `platforms/windows/tsf` 移植，之後大幅改寫、現況可能與上游不同；逐檔清單見
  [`legal/THIRD-PARTY-NOTICES.md`](legal/THIRD-PARTY-NOTICES.md) 第 17 節。repo 的
  `testdata/golden/` 也由它帶入。
- **Mozc OSS `dictionary_oss` 3.35.6354**（BSD-3-Clause AND NAIST-IPAdic AND
  ICOT；沖繩辭書 Public Domain）：日文詞典。用了 `dictionary00`～`dictionary09`
  共 1,289,076 列、`id.def` 與連接成本表，去重後是 1,220,427 詞條、983,412 詞面、
  2,672 個 context；也參考它的詞成本、連接成本與 Viterbi 文節合併行為。
- **小麥注音 McBopomofo**（MIT）與其上游 **libtabe**（BSD）：注音詞庫。用了
  `BPMFBase.txt` 26,535 列、`BPMFMappings.txt` 145,603 列、`phrase.occ` 161,806 列、
  破音字優先表 611 列；也參考兩字以上才加詞、聲調選填、候選翻頁、全形標點與大千鍵位。
- **libchewing-data 的 `chewing_v4`**（CC-BY-4.0）：注音 bigram。`tsi_unigram.arpa`
  與 `bigram_p50.arpa` 產出 7,028,326 筆 bigram；符號選單的分類也參考 libchewing
  的 `symbols.dat`。
- **OpenCC 1.4.2**（Apache-2.0）：簡繁轉換。repo 內放了 5 個字典共 8,799 行
  （`TSCharacters`、`TSPhrases`、`TWVariants`、`TWVariantsRevPhrases`、
  `CJK_Compatibility_Ideographs`）；比對流程照 `tw2s` 的正規化、分段與最長匹配。
- **BopoMola／善解輸入法**（逐檔 CC-BY-SA-4.0、MIT、BSD-3-Clause、政府資料開放授權
  條款第 1 版、CC0）：注音詞庫的合併層。用了小麥基底差分、變調 3,021 列、名單層
  8,554 列、ACG 詞包 45,016 列、IT 詞包 1,021 列、美妝詞包 539 列；合併後 650,649
  詞條（原 271,170，新詞面 370,643），分數改用自家 LM 計分。repo 的
  `testdata/eval/bopomola/` 是它的 `eval/` 子集 9 檔 845 行，逐字相同（CC0）。
  另有 `tools/evalstats.py` 的衍生程式（`scripts/eval/stats.py`，Apache-2.0，已修改）。
- **全字庫 CNS11643**（政府資料開放授權條款第 1 版）：注音屬性與 CNS→Unicode 對照。
- **CC-CEDICT**（CC-BY-SA-4.0）：注音詞條與拼音，未取釋義。
- **中文維基百科**（CC-BY-SA-4.0）：文字衍生的詞頻與 n-gram，當語言模型 fallback。
- **內政部、教育部統計處、健保署、檔案管理局**等政府開放資料（政府資料開放授權條款
  第 1 版）：地名、學校、醫院與機關名稱。
- **English Speller Database／SCOWL**（SCOWL permission）：`words.bin` 的 82,015 個
  英文詞；排序用 ESDB 的 size prior 加自家產品詞先驗。
- **Jinen v2 small**（CC-BY-SA-4.0）：日文神經轉換的預設模型，72,123,008 bytes 的
  Q4_K_M GGUF 與 tokenizer；作者 Hitoshi Togasaki，訓練語料部分使用國立國會圖書館
  書誌資料。
- **Funmula `0c-sequence-d512`／`0c-punct-d512`**（MIT，第三方模型）：注音選字與注音
  標點。選字模型以本地轉出的 Q8_0 GGUF（35,515,136 bytes）隨 MSI 散布；標點模型
  自 2026-11-20 起不再使用，也不散布。
- **GPUI Kit** 與 **GPUI（Zed）**（Apache-2.0）：`ht-settings-ui` 的視窗、繪圖與 UI
  元件（`gpui-kit` 等 5 個 crate 0.10.0、`gpui-pre` 0.3.12）。
- **Mozkey**（BSD-3-Clause）：日文學習與神經轉換的行為參考，包括 rollback window、
  弱負向訊號、feedback 最短長度與模型輸出的驗證順序；未取用其程式碼。
- **vChewing／唯音**（前身「威注音」，MulanPSL-2.0；核心 LGPL-3.0）：符號選單分頁與
  加詞至少兩個字的行為參考。
- **RIME `rime-prelude`**（LGPL-3.0）：符號分類與順序的參考；注音 42 個中 37 個出自
  `/zy`、5 個聲調出自 `/sd`，編號 62 個分散在 5 個分類。是否照抄待確認，見法務稽核
  第 19 節。
- **CPython 3.12 `big5` codec**（PSF-2.0，全文與散布方式待確認）：
  `crates/ht-core/data/big5/big5.bin` 的 13,710 筆 Big5→Unicode 映射由它產生。
- **Inno Setup 繁體中文翻譯檔**（GoneTone，6.5.0+）：`setup.exe` 的繁中介面字串，
  只在建置時讀取。

Rust 依賴的授權與全文見 [`legal/RUST-THIRD-PARTY-NOTICES.md`](legal/RUST-THIRD-PARTY-NOTICES.md)；
完整的散布帳本見 [`legal/README.md`](legal/README.md)。

## 授權

AGPL-3.0-only，見 `LICENSE`。第三方詞典、模型與資料的散布帳本見
[`legal/README.md`](legal/README.md)，授權與署名見
[`legal/THIRD-PARTY-NOTICES.md`](legal/THIRD-PARTY-NOTICES.md)，完整聲明見
[`NOTICE`](NOTICE)。
