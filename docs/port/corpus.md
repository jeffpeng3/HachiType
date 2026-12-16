# corpus：文字 → 全部轉按鍵 → `ht-replay` fixture ＋非首選紀錄

`ht-replay corpus`（`crates/ht-replay/src/corpus.rs` 與
`scripts/corpus_text.py`）把一段文字——網頁抽出的可見文字或純文字檔——依
換行／標點切成 segment，再逐段轉成使用者按鍵、**實際跑引擎**觀察候選清單，
產生 `ht-replay` fixture，並把「候選不是首選」與「讀音／候選找不到」記在
報告裡。它不改引擎行為、不改 protocol shape、也不改既有 fixture；fixture
的編輯仍歸 `scripts/fixture_editor.py`（那個腳本不開引擎）。

```
文字來源 ──► corpus_text.py（HTML／URL 抽可見文字，stdlib）
         └─► --text-file（UTF-8 純文字）
        ▼
   segment_text()：換行／標點切段（保留原文字與全文位置）
        ▼
   plan_chunks()：中文詞／字、日文詞／かな、ASCII、空白、標點
        ▼
   逐個輸入單位送引擎（Driver＋真 backend）：注音鍵／羅馬字鍵／ASCII／反引號前導
        ▼
   候選清單 index=0 → Enter；index>0 → select step＋紀錄；preedit 即目標 → Enter；
   找不到（候選與 preedit 都沒有）→ 該段失敗
        ▼
   testdata/replay/generated/<source>-<n>.json ＋ 報告（stdout／JSON）
```

## 用法

```sh
# 純文字（離線、可重現；測試都走這條）
cargo run -p ht-replay --features dev --bin ht-replay -- \
  corpus --text-file page.txt --out-dir /tmp/opencode/corpus-out --in-process

# 本機 HTML（用 scripts/corpus_text.py 抽可見文字）
cargo run -p ht-replay --features dev --bin ht-replay -- \
  corpus --html-file page.html --out-dir /tmp/opencode/corpus-out --in-process

# 網頁（urllib；失敗會明確報錯）
cargo run -p ht-replay --features dev --bin ht-replay -- \
  corpus --url https://example.org/page --name example --out-dir /tmp/opencode/corpus-out --in-process

# 報告 JSON + 不寫 expect_document（exploratory）
cargo run -p ht-replay --features dev --bin ht-replay -- \
  corpus --text-file page.txt --report /tmp/opencode/corpus-report.json --no-expect

# 跑產生的 fixture（與其他 fixture 相同）
cargo run -p ht-replay --features dev --bin ht-replay -- \
  run-all /tmp/opencode/corpus-out --in-process
```

| 選項 | 說明 |
|---|---|
| `--text-file <path>` | 純文字檔（UTF-8）。三者恰好選一個 |
| `--html-file <path>` | 本機 HTML；呼叫 `scripts/corpus_text.py html <path>` |
| `--url <url>` | http／https 網址；呼叫 `scripts/corpus_text.py url <url>` |
| `--out-dir <dir>` | fixture 輸出目錄，預設 `testdata/replay/generated`（已 gitignore） |
| `--name <name>` | 來源名稱與檔名前綴（預設：檔名 stem／URL host 的 slug） |
| `--report <path>` | 整份報告寫成 JSON（`CorpusReport`） |
| `--no-expect` | 不寫 `expect_document`（仍跑引擎、仍記觀察與報告） |
| `--split-after <chars>` / `--split-before <chars>` | 取代預設切段字集（詳下） |
| `--max-chars <n>` | 一段最多 n 個字（0＝不切；預設 0） |
| `--ja-fallback unicode\|fail` | 日文讀音送鍵沒產出目標時，改用 Unicode 前導（預設）或直接失敗 |
| `--retrieved <YYYY-MM-DD>` | 寫進 `source.retrieved`（不給就不寫；避免每次跑都變） |
| `--data <dir>` / `--in-process` / `--engine <path>` / `--quiet` | 同其他子命令（`--in-process` 快、無子行程；預設 spawn 真 `ht-engine`） |

JSON 報告一筆與 stdout 一樣的內容；exit 0 表示所有 segment 都產生成功，
有任何 segment 失敗回 exit 1（失敗段仍印在報告裡）。`corpus` 需要
`--features dev` 的 bin（與其他子命令相同；不在出貨清單）。

## 文字來源（Python stdlib）

`scripts/corpus_text.py`（只用 stdlib：`urllib`／`html.parser`）：

- `url <url>`：`urllib.request` 抓 HTML，帶禮貌 UA（`hachitype-corpus/0.1
  (dev tool; ...)`）、20 秒 timeout。只接受 `http`／`https`；DNS／連線／
  HTTP 狀態錯誤都會是清楚的訊息並 exit 1（不猜、不改試其他來源）。
- `html <path>`：讀本機檔案再抽文字（UTF-8 BOM 可、meta charset 也可）。
- 抽文字規則：略過 `script`／`style`／`noscript`／`head`／`template`／`svg`／
  `iframe` 等非可見內容；區塊標籤（`p`、`div`、`li`、`h1`–`h6`、`br`、`tr`
  …）前後換行，行內標籤直接相接；`html.parser`（`convert_charrefs`）解
  entity；行內空白（含 tab、NBSP `\u00a0`、全形空白）合併成一個半形空白、
  去行頭尾、丟空行，最後以 `\n` 結尾。
- 編碼：`Content-Type` charset → `<meta charset>` → 試 utf-8 → 試 big5 →
  utf-8 容錯（stderr 提醒）。

Rust 端找 `scripts/corpus_text.py` 的方式與 `locate_engine` 類似：由
`CARGO_MANIFEST_DIR` 往上兩層推 repo 根。要在 repo 裡跑；沒有 Python 或不想
用 Python 時走 `--text-file`。Python 直譯器預設 `python3`，可用
`HT_CORPUS_PYTHON` 覆寫。測試不打外網：`scripts/test_corpus_text.py` 用本機
字串／暫存檔，URL 成功路徑另外開 `127.0.0.1`、port 0 的 `http.server`
loopback（只在本機 socket，不連外部網路）。

## 切段

`SplitRules`（`crates/ht-replay/src/corpus.rs`）預設：

- `split_after`：`。．！？!?.,，、；;：:）)］]｝}」』】〕》〉”’`（句末、逗號、
  頓號、分號、冒號、收尾括號／引號後面切，標點留在前一段）
- `split_before`：`（(［[｛{「『【〔《〈“‘`（開頭括號／引號前面切，括號跟著
  後面的文字）
- 換行（`\n`／`\r\n`／`\r`）一律切段。
- 每段頭尾空白去掉、空段略過；`Segment { index, line, start, end, text }`
  的 `start`／`end` 是在全文（含換行）裡的字元索引，`line` 是 1 起算的行號。

例子：`今天天氣很好，我們去公園。\n「早安」` →
`今天天氣很好，`／`我們去公園。`／`「早安」`。
`天氣（預報）很好` → `天氣`／`（預報）`／`很好`。

`--split-after`／`--split-before` 直接取代上面兩個字集（傳空字串＝不按該
類切）；`--max-chars` 加上長度上限。`expect_document` 是**切完段、去掉頭尾
空白後**的文字；原位置與行號寫在 `source.note`（`segment n/N（行 L，字元
a..b）`）。換行本身不進任何 fixture 的文件（每段一份 fixture）。

## 文字 → 按鍵

`plan_chunks()` 把一段文字切成輸入單位 `Chunk { kind, target }`：

| 種類 | 條件 | 轉換 |
|---|---|---|
| `zh` | 漢字、段內沒有かな（或中文詞庫匹配比日文詞典長） | 詞庫最長匹配（`MAX_WORD_CHARS = 8`，先 `words.tsv` 再 `chars.tsv`）→ 讀音 → 注音鍵 |
| `ja` | かな連續段；段內有かな時的漢字（mozc 匹配不短於中文詞庫匹配） | mozc 讀音 → かな → 羅馬字鍵 |
| `ascii` | 可列印 ASCII 連續段（含空格與 ASCII 標點） | 切英文模式，直接打 ASCII 字元（空白是 `Space`），打完切回中文 |
| `space` | 夾在 CJK 之間的空白 | 閒置 `Space`（宿主打一個空白進虛擬文件） |
| `punct` | 其他非 ASCII 標點（全形標點等） | 反引號前導（見下） |
| `other` | 其他非 ASCII 字元（全形英數、表情符號…） | 反引號前導試；不行就 Unicode 前導 |

`target` 是送完按鍵後虛擬文件要出現的文字。

### 中文：lexicon（`lexicon/chars.tsv`、`lexicon/words.tsv`）

- 資料根由 `--data`／`HT_TESTDATA`／`HT_DATA`／repo 兄弟 `hachitype-data`
  決定（同其他子命令）。
- 只掃一次兩個 TSV，**只收**全文裡可能出現的子字串（長度 ≤ 8）當過濾條件，
  不把 22 萬詞全放進記憶體。格式：前兩欄「詞面、讀音」，`#` 開頭是註解。
- 讀音是空白分隔的注音音節；每個音節用
  `ht_core::zh::syllable::Syllable` ＋ `ht_core::zh::keyboard::Keyboard`
  轉按鍵（與引擎同一份鍵位，不另抄表），沒有聲調補一聲鍵（`Space`），空白
  音節在 fixture 寫成 `Space` token。
- 一個詞面可能有多個讀音（多音字／詞）：**不猜**，依檔案順序逐一送進引擎，
  選第一個「候選窗真的出現目標字面」的讀音；全部失敗就把每個讀音的原因列成
  該段失敗原因。找不到詞／字讀音也是明確失敗（`lexicon` 缺檔則整支工具報錯）。
- 多字詞（例：`你好` ㄋㄧˇ ㄏㄠˇ）的候選窗常常只列最後一個音節（首選 `好`），
  整段詞面是在 preedit 裡、`Enter` 送出 preedit：這種「`preedit == target`」跟
  `ja` 一樣算成功，送 `Enter` 後驗證文件；`first_choice`／`selected_index` 都記
  `null`（不是從候選清單選的），`candidate_count`／`candidates` 照實記下，不加
  `select` step。只有候選窗與 preedit 都沒有目標才失敗。

### 日文：mozc 字典（`mozc-*/dictionary*.txt`）

- 找資料根裡 `mozc-*` 且含 `dictionary00.txt` 的目錄（找不到只留 warning，
  日文輸入單位會被報「mozc 字典沒有讀音」）。
- 同一個 surface 可有多筆（不同讀音／cost）：全部收下、依 cost 排序去重；
  片假名讀音轉平假名。
- かな → 羅馬字：由 `ht_core::ja::input::default_romaji_table()` 反推別表記，
  候選依偏好排序（Hepburn 常見拼法優先、避免 `x`／`l` 前綴；`っ` 試促音重疊
  再 `xtu`／`ltsu`；`ん` 依下一個かな開頭試 `n`／`nn`／`n'`），**每一組都
  用 `ht_core::ja::input::RomajiInput` 跑一次狀態機驗證**真的打得出來才算。
- 一個讀音可能有多組羅馬字拼法：逐一送引擎（最多試 6 組），選第一個候選窗
  含目標字面（或 preedit 就是目標，例如 かな 直接顯示）的拼法。濁音／促音／
  長音／小寫假名都走這條（例子：`きょう`→`kyou`、`がっこう`→`gakkou`、
  `コーヒー`→`ko-hi-`、`んあ`→`n'a`）。
- 找不到讀音，或所有讀音／拼法送進混打引擎後候選都不含目標：預設
  `--ja-fallback unicode` 改用反引號 Unicode 前導逐字插入（報告與 fixture
  note 都明確標示），`--ja-fallback fail` 則讓該段失敗。最常見的退路是短
  かな（`の`＝`no`、`に`＝`ni`、`と`＝`to`、`を`＝`wo`）：混打把這些按鍵
  當成注音（`ㄙㄟ` 等），日文 lane 沒接手。

### 英文／ASCII

可列印 ASCII 連續段（含空格與 ASCII 標點）整段當一個輸入單位：先送一個
`{"event":{"kind":"toggle"}}` 切英文模式，逐字送 `key` token（空白是
`Space`），驗證每一步虛擬文件都多了那個字，最後再 `toggle` 切回中文。每一步
都有 `expect`（`english: true/false`；字元步只有虛擬文件檢查由 driver 做，
不寫 expect）。英文的大寫字母直接是該字元的 token（`H`）。

### 標點：引擎自己決定按鍵（不另抄對照表）

- ASCII 標點只要在 ASCII 連續段裡就當 ASCII 字元打（英文模式）。
- 全形標點（`，。、；：？！「」『』（）…` 等）走**反引號前導**：在 zhuyin
  預設設定下，直接送 `<` 之類的鍵只會打半形字面，全形標點是 `` ` `` 加一
  個鍵（例如 `` `,`` → `，`、`` `.`` → `。`、`` `'`` → `、`）。
- 本工具不硬抄這張前導表：對每個沒見過的標點字，拿引擎試 `` ` `` ＋ 各
  可列印 ASCII 鍵（全形 ASCII 先猜半形原字元，再試常見標點鍵與其餘），找
  「前導後 preedit 就是目標」或「前導後候選窗含目標（前導變體，例如
  `` `[`` 的第一項是 `［`、第二項 `「`）」的方案；試出來的方案在整次產生
  流程快取，所以與引擎當下鍵位一定一致。前導變體若目標不是第一項，就是一
  筆非首選紀錄並在 fixture 加 `select` step（例：`「` 是 index 1，首選 `［`）。
- 探測時某個鍵若被引擎拒絕（或 token 解析失敗）只**跳過該鍵**繼續試下一個，
  不會讓整個探測失敗——否則前導表沒有的字永遠到不了 Unicode 後備。
- 字面加號 `+` 是合法的單一按鍵 token（`KeyToken::parse("+")` 視為 `HostKey::char('+')`；
  `Ctrl++` 這類串法仍不支援）。所以 ASCII 段的 `a+b`、前導探測鍵裡的 `+` 都
  正常。
- 前導表沒有的標點或 `other` 字元：改用反引號 Unicode 前導
  （`` `u<hex>Space``，例：`` `u306eSpace`` → `の`、`😀`→`` `u1f600Space``），
  報告註明。`😀`、`——`（切成兩個 `—`）會落到這條；`＋`（全形加號）引擎的
  前導表有 `` `+ ``，走的是 `prefix`，不是 Unicode。

## 候選清單與非首選紀錄

每個輸入單位送完按鍵後讀引擎回的 `HostFrame`：

1. 目標字面在 `candidates`（候選窗）第 `index` 項：
   - `index == 0`：`first_choice: true`，送 `Enter` 送出（`expect.committed: 目標`）。
   - `index > 0`：`first_choice: false`，fixture 加 `select: <index>` step（`expect`
     記 `selected_index`／`first_choice`（首選字面）／`selected`），選取後若
     引擎直接提交（注音非選取模式）就不再 Enter，若只套用（前導變體／選取
     模式）再補 `Enter`；`expect.committed` 同樣是目標。
2. 目標不在候選窗、但 **preedit 已經等於目標**：這是 zh（多字詞，例 `你好`）、
   ja（かな直接顯示）與 `unicode` 前導的共同成功例外；送 `Enter` 送出 preedit，
   `first_choice`／`selected_index` 都記 `null`（不是從候選清單選的），
   `candidate_count`／`candidates` 照實記，不加 `select` step。Unicode 前導即使
   候選窗剛好也含目標，也不記成非首選（避免 stdout 印出不存在的選取 index）。
3. 目標不在候選窗、preedit 也不是目標（或讀音轉不出來）：這個輸入單位失敗 →
   該 segment 失敗、不寫 fixture、不寫假通過；原因列在報告
   `entries[i].failures`（含讀音、preedit、候選摘要）。
4. 全部輸入單位都送完後，虛擬文件必須**等於原 segment**，否則也判失敗（不會
   模糊帶過）。
5. 全部成功才寫 fixture：`expect_document` 是 segment 文字（`--no-expect` 時
   不寫）；`source = { "kind": "corpus", url?, retrieved?, note: "segment n/N（行
   L，字元 a..b）；來源：..." }`；`driver = "adapter"`；`settings = {}`（固定
   預設：`learning=false`、不讀使用者設定）；每步 `note` 標出詞、讀音或按鍵
   的用途。

「候選窗」是 `HostFrame` 回的清單（非選取模式約 10 項、選取模式約 12 項；
本引擎目前回 39–74 項的案例也有，實際長度以 frame 為準）。目標的 index
必須落在這個窗內才選得到；落在窗外時本工具**沒有**辦法翻頁找 index，會報
失敗而不是猜。

報告的 `non_first_choice()`／stdout 最後一節「非首選」列出所有
`first_choice=false` 或 `selected_index>0` 的輸入單位（segment index、種類、
目標、`selected_index`、`candidate_count`、`candidates` 摘要）。JSON 報告
（`--report`）的 `ChunkReport` 欄位：

```json
{
  "kind": "zh", "target": "紫", "method": "zhuyin", "reading": "ㄗˇ",
  "keys": ["y", "3", "select:4"],
  "first_choice": false, "selected_index": 4, "candidate_count": 39,
  "candidates": ["子", "y3", "只", "仔", "紫", "…"],
  "notes": ["…讀音試錯原因…"]
}
```

`method`：`zhuyin`、`romaji`、`ascii`、`prefix`（前導直接插入）、
`prefix-variant`（前導變體候選）、`unicode`（Unicode 前導退路）、`literal`
（空白）。`SegmentReport` 有 `index/line/start/end/text/status/fixture/chunks/
failures`；`CorpusReport` 有 `source/chars/segments/ok/failed/warnings/entries`。

## 輸出檔

- 預設 `testdata/replay/generated/<source>-<n>.json`（`<n>` 是 segment index
  0 起算）；`--out-dir` 改目錄。目錄不在版控（`.gitignore` 已加
  `/testdata/replay/generated/`），網路內容不要 commit。
- 檔是 `Fixture::save` 的穩定格式（與 `scripts/fixture_editor.py format` 逐
  位元組相同）；`ht-replay run`／`run-all` 可直接重播。

## 測試與驗證

```sh
# 不用資料、不用引擎的單元測試（切段、plan_chunks、注音鍵、かな↔羅馬字）
cargo nextest run -p ht-replay corpus::tests

# 真資料＋真引擎（in-process；缺資料照 report_missing 跳過）
export HT_TESTDATA="$(git rev-parse --path-format=absolute --git-common-dir)/../../hachitype-data"
cargo nextest run -p ht-replay --test corpus_e2e

# Python 抽文字（不打網路）
uv run python scripts/test_corpus_text.py
```

`crates/ht-replay/tests/corpus_e2e.rs` 驗：中／英／標點的 fixture 產生 →
每份 `Fixture::validate` ＋穩定格式 round-trip → `run_fixture`（in-process）
通過且 `expected_document` 等於 segment；`紫`（首選 `子`）產生
`first_choice=false`、`selected_index=4`、`select` step 且重播通過；`「」`
前導變體 index 1 的 `select` step；`你好` 以 preedit 送出成功（`first_choice`
`null`、無 `select` step、重播文件是 `你好`）；`a+b`／`＋`／`😀`／`——`
全部成功（`+` 字面按鍵、`＋` 走 `prefix`、`😀` 與 `—` 走 `unicode` 前導）且
重播通過；`あいう` 的 Unicode 多字元路徑 `first_choice`／`selected_index` 皆
`null`、非首選 0 筆、stdout 不印假 index、fixture 無 `select` step 且重播文件
是 `あいう`；`今日は、`
用 mozc 讀音 `きょう`；`の` 讀音鍵被混打當注音 → Unicode 後備、`--ja-fallback
fail` 時該段失敗且不寫檔；`𠀀`（lexicon 沒有）失敗且不寫假通過；
`--no-expect` 仍跑引擎、文件等於原 segment。

`scripts/test_corpus_text.py` 另外用本機 `http.server`（`127.0.0.1`、port 0，
不連外網）測 `--url` 成功路徑：`fetch_url()` 與 CLI `url` 都回傳抽好的可見
文字，不是原始 HTML。

## 限制／已知取捨

- **簡繁／異體**：不做轉換（沒有轉換表）；簡體字在 lexicon 沒讀音就失敗。
- **多音字**：靠「逐一讀音送引擎、看候選」解，找不到就失敗並回報；不去改
  引擎的候選排序，也不靠詞頻硬猜。
- **日文漢字詞沒有かな的段**（例如單獨的 `今日`）：依段內是否出現かな判斷
  語言；沒有かな時走中文詞庫（`今日` 讀 ㄐㄧㄣ ㄖˋ），所以純漢字日文片語要
  有かな才走日文。`日文讀音鍵被當成注音`（`の`／`に`／`と`／`を` 等短かな）
  預設用 Unicode 前導插入，報告標 `method: "unicode"`；`--ja-fallback fail`
  可以嚴格失敗。
- **候選窗有限**：只看 `HostFrame` 回來的候選清單，不翻頁；目標在窗外就是
  失敗。
- **前導變體只有候選窗內的前幾項**：`「」『』【】` 等在前導變體清單前段，
  選得到；更後面的變體（或前導表完全沒有的字，例如 `——`）走 Unicode 前導。
  多字元標點（`……`、`——`）會被切成單字元輸入單位；`……` 的每個 `…` 是
  前導 `-` 的第 2 項（非首選）。
- **切段是規則不是分詞**：預設在句末／逗號等切，`3.14` 這類數字小數點也會
  被切（可用 `--split-after` 調整）；段頭尾空白被去掉，原文位置記在
  `source.note`，`expect_document` 是去掉頭尾空白後的 segment。
- **文字長度**：`Readings` 只為全文子字串建索引（最多 8 字），大頁面仍是一
  次掃 lexicon＋mozc（mozc 約 93MB）；每段開一條新引擎 session（in-process
  很快；子行程模式每步都要 IPC，慢很多，建議 `--in-process`）。
- **子行程模式**：與其他子命令相同，預設 spawn 真 `ht-engine`；`--in-process`
  走 `Engine::handle`（請求／回應仍經一次 JSON 往返）。
- **網路**：`--url` 只用 stdlib、不處理 JS 動態內容、不跟登入／paywall；抓
  不到就失敗（要離線請存 HTML 再用 `--html-file`）。測試一律不連網。
- **不改既有 fixture**：本工具只寫 `--out-dir`；不會動 `testdata/replay/*.json`
  或 `docs/port/replay.md`、`crates/ht-replay/src/trace.rs`。
- **不做 Windows GUI／TSF 真機**：與其他 `ht-replay` 子命令一樣在 Linux 驗；
  adapter driver 只模擬 TSF 的按鍵路徑（Probe→Key→KeyUp、`commit_first`、
  虛擬文件），沒有模擬 caret／候選窗 UI。
