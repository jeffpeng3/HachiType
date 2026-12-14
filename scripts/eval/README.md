# BopoMola 評測集接入

把 [BopoMola](https://github.com/BoBoYCH/BopoMola)（參考 repo 路徑見下）的評測集
轉成 `ht-eval` 能跑的形式，對目前 main 的引擎量 baseline。任務簡報與授權限制見
`/tmp/opencode/task-eval-sets.md`；本目錄只放「怎麼取得」與轉檔程式，**BY-ND 內容
不進版控**。

## 目錄Contents

```
scripts/eval/
  prepare-root.sh        # 建立 worktree 外的共用評測資料根（可重複跑）
  bopomola-readings.py   # 產生 trap／daily／moedict 的注音讀音（本機快取）
  split.sh               # 產生／核對 tune／holdout 切分清單
  holdout.sh             # tune 與 holdout 各跑一次＋stats.py compare
  stats.py               # 配對統計（McNemar、bootstrap、MDE）
testdata/eval/bopomola/
  # 已收進版控（CC0）：
  dev/*.txt              # user-typing 76、user-reported 203、existing 109、
                         #   homophones 165、oov 25
  sets/trap.txt 64       # 自寫陷阱集（無讀音欄）
  sets/daily.txt 45      # 自寫日常集（無讀音欄）
  learn/cases.tsv 70     # 學習回歸 14 組×5
  probe/s2r-probe.txt 83 # 變調探針
  split/holdout.txt      # CC0 集合的 holdout case id（seed 20261212，169 題）
  # 本機取得（gitignore，不散布）：
  sw/sensitive-reading.txt 11  # 降權回歸；上游未標示授權，需向上游確認
  probe/colloq-probe-words.tsv # 口語詞表；CC BY-ND 3.0 TW（教育部）；未評分
  # 本機快取（gitignore）：
  generated/             # 產生讀音檔
  split/holdout-nd.txt   # moedict／sw 的 holdout id；CC BY-ND，只留本機
```

## 授權boundary

| 檔案 | 授權 | 進版控？ |
|---|---|---|
| `dev/*.txt`、`sets/trap.txt`、`sets/daily.txt`、`learn/cases.tsv`、`probe/s2r-probe.txt` | CC0 | **是** |
| `sw/sensitive-reading.txt`（降權回歸） | 上游未標示授權（`LICENSES/data.md` 沒列、檔頭沒寫），需向上游確認 | **否**，只留本機（gitignore） |
| `probe/colloq-probe-words.tsv`（口語詞表） | CC BY-ND 3.0 TW（教育部辭典；`LICENSES/data.md`、檔頭均有載） | **否**，只留本機（gitignore） |
| `sets/moedict.txt`（教育部例句抽樣） | CC BY-ND 3.0 TW | **否**，只留本機 |
| `variants.tsv`、`forms.tsv`、`forms-extra.tsv`（同義寫法判準） | CC BY-ND 3.0 TW | **否**，只留本機 |
| `accept/*.tsv`（逐列可接受答案） | 句子 CC0／依據欄 BY-ND | **否**，只留本機 |
| `generated/*.readings`（產生讀音） | 小麥注音詞庫衍生（MIT） | **否**，本機快取（gitignore） |
| `split/holdout.txt`（CC0 集合的 holdout id） | CC0 | **是** |
| `split/holdout-nd.txt`（moedict／sw 的 holdout id） | 上游 CC BY-ND 3.0 TW／授權未明 | **否**，只留本機（gitignore） |

## 怎麼取得 BopoMola 參考 repo

`moedict.txt`、`variants.tsv`、`forms.tsv`、`sw/sensitive-reading.txt`、
`probe/colloq-probe-words.tsv` 與產生讀音所需的 S0 詞庫都在 BopoMola 參考 repo，
**不進 ht 版控**。取得方式：

```sh
# 參考 repo（本機參考，不進 ht repo）
git clone <bopomola> <參考根>/bopomola
cd <參考根>/bopomola
git checkout b310201   # 本任務固定的 commit
```

需要其中的：
- `reference/proto/ime.py`：`to_syllables`（產生讀音用）。
- `data/lexicon/mcbpmf-data.txt`：S0 詞庫（小麥注音，MIT）。
- `eval/sets/moedict.txt`：教育部例句抽樣（BY-ND，只評測）。
- `eval/sw/sensitive-reading.txt`：降權回歸（上游未標示授權，需向上游確認；只評測）。
- `eval/probe/colloq-probe-words.tsv`：口語詞表（CC BY-ND 3.0 TW，教育部；只評測）。

路徑可用環境變數 `HT_BOPOMOLA_REF` 覆寫（預設是 repo 上一層的 `ref/bopomola`，
由 git 共同目錄推出）。

### 本機取得不進版控的評測檔

`sw/sensitive-reading.txt` 與 `probe/colloq-probe-words.tsv` 不進版控（授權見上）。
要在本機評分／參考時，從參考 repo 拷貝到 ht 的對應路徑（已被 gitignore，不會誤加）：

```sh
REF=${HT_BOPOMOLA_REF:-$(dirname "$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")")/ref/bopomola}
cp "$REF/eval/sw/sensitive-reading.txt"     testdata/eval/bopomola/sw/
cp "$REF/eval/probe/colloq-probe-words.tsv" testdata/eval/bopomola/probe/
```

`sw/sensitive-reading.txt` 存在時 `ht-cli bench` 會評分它（11 列）；缺少時該集
跳過並提示（與 `trap`／`daily`／`moedict` 相同）。`colloq-probe-words.tsv` 是詞表，
不評分，拷貝供未來探針參考。

## 怎麼產生讀音

`trap`／`daily`／`moedict` 沒有讀音欄；用 BopoMola 的 `to_syllables`（S0 詞庫最佳
讀音）產生到本機快取：

```sh
python3 scripts/eval/bopomola-readings.py          # 產生到 testdata/eval/bopomola/generated/
python3 scripts/eval/bopomola-readings.py --check  # 只驗證可讀性，不寫檔
python3 scripts/eval/bopomola-readings.py --out <評測根>/generated  # 指定輸出目錄
```

`--out` 預設維持 `testdata/eval/bopomola/generated/`（既有用法不變）；共用根請用
`--out <root>/generated`，或直接跑 `scripts/eval/prepare-root.sh`（見下）。

產生是**確定性的**：同一份詞庫＋同一組句子，輸出固定（已驗證兩次輸出 SHA-256 相同）。
依賴 BopoMola 參考 repo（見上）。

## 可重現 baseline：共用評測資料根

baseline 的 1151 題需要三份**不進版控**的本機檔：

```
generated/*.readings            # 產生讀音（小麥詞庫衍生）
sw/sensitive-reading.txt        # 降權回歸（上游授權未明）
probe/colloq-probe-words.tsv    # 口語詞表（CC BY-ND）
```

它們原本只存在於當初產生它們的那個 worktree；乾淨 checkout 直接跑
`cargo run -p ht-cli -- bench` 會少掉 trap／daily／moedict／sw，變成
**n=731**。分母不一致，任何「有沒有退步」的比較都不可靠。

所以評測資料根一律放在 **worktree 外**的共用目錄，用 `scripts/eval/prepare-root.sh`
建立（冪等，重跑會覆寫成同樣內容）：

```sh
scripts/eval/prepare-root.sh                          # 預設 --out <repo 上一層>/eval/bopomola
scripts/eval/prepare-root.sh --out /tmp/eval-root-test  # 或指定目錄
```

腳本做的事：

1. 把此 repo **tracked** 的 `testdata/eval/bopomola/` 複製到 out。
2. 用 `bopomola-readings.py --out <out>/generated` 產生讀音。
3. 從 BopoMola 參考 repo 複製 `eval/sw/sensitive-reading.txt` 與
   `eval/probe/colloq-probe-words.tsv`。
4. 印出每集題數與總計，**總計必須是 1151**，否則以非 0 結束。
5. 寫 `MANIFEST`（題數、產生時間、ht commit、參考 repo commit）。

參考 repo 或小麥詞庫不存在時會直接報錯並列出取得指令，不會靜默跳過
（靜默跳過正是分母漂移的來源）。參考 repo 路徑可用 `HT_BOPOMOLA_REF` 覆寫。

第 1 步也會把版控內的 `split/holdout.txt` 複製到共用根；`split/holdout-nd.txt`
是本機檔，prepare-root 不會覆寫它。

任何 worktree 都用同一個根跑：

```sh
scripts/eval/prepare-root.sh
cargo run --release -p ht-cli -- bench \
  --root <評測根> \
  --data <資料根>/build-zh-merged-b --top 32
```

期望輸出（`--exact`，即改動前的精確比對）：**n=1151、top-1 848、top-5 1088、top-10 1105、oracle@32 1128、OOV 23**
（73.7%／94.5%／96.0%／98.0%／2.0%）。不同 worktree 只要 `--root` 指到同一個根，
這些數字必須完全相同。**不加 `--exact` 時預設是寬鬆對照，top-1 會比上面高**（同義寫法
不再算錯）；兩組要一起報，見「寬鬆對照」。

為什麼不進版控：這三份檔的授權見上表——`sw/sensitive-reading.txt` 上游未標示、
`colloq-probe-words.tsv` 是 CC BY-ND 3.0 TW、`generated/*.readings` 是小麥詞庫
（MIT）的衍生工作。進 repo 等於散布，違反「BY-ND 只留本機」的既有約定；改成
本機產生＋共用根，既不散布又能讓所有 worktree 用同一份分母。

## 調參與驗收切分（tune／holdout）

拿同一批 1151 題調參又驗收會過擬合：lm-ship 這幾輪（BC13、排除 `藝|店`、
pseudo-low）都看過全部題目。現在把題目切成兩半：

* **tune**：調參只看這一邊（920 題）。
* **holdout**：調參時不看，只在宣稱改善時跑（231 題）。

### 切分規則

- 固定種子 `20261212`；對 case id（`集合/列號`，例如 `dev/existing/7`）做
  FNV-1a 64 hash（種子前端混入）再過 splitmix64 混雜，排序後取前 20%
  （四捨五入）為 holdout。2026-12-14 前只用 FNV-1a，連號 id 的 hash 群聚
  （daily 的 holdout 恰好是 1–9、moedict 有 59 連號），不是隨機切分；
  splitmix64 把低位元打散後重切，分配題數不變、成員改變。
- **按集合分層**：11 個集合各自切，不會有某個集合整批落在同一邊。
- 不看檔案順序或時間；同一份題庫＋同一 seed 產生逐位元組相同的清單
  （`scripts/eval/split.sh` 每次都會再產生一次到暫存目錄比對）。
- `tune` 是 holdout 的補集：`--split tune` 直接留「不在清單上的題目」，
  所以 `tune + holdout == all` 是構造保證，`--rowstats` 的列也一一對應。

目前分配（seed `20261212`，`--split` 的 `n` 加總）：

| 集合 | n | holdout | tune | id 清單 |
|---|---:|---:|---:|---|
| dev/user-typing | 76 | 15 | 61 | CC0 |
| dev/user-reported | 203 | 41 | 162 | CC0 |
| dev/existing | 109 | 22 | 87 | CC0 |
| dev/homophones | 165 | 33 | 132 | CC0 |
| dev/oov | 25 | 5 | 20 | CC0 |
| sw/sensitive-reading | 11 | 2 | 9 | 本機（BY-ND／授權未明） |
| probe/s2r-probe | 83 | 17 | 66 | CC0 |
| learn/cases | 70 | 14 | 56 | CC0 |
| trap | 64 | 13 | 51 | CC0 |
| daily | 45 | 9 | 36 | CC0 |
| moedict | 300 | 60 | 240 | 本機（CC BY-ND） |
| **總計** | **1151** | **231** | **920** | |

### 清單放哪裡

- `split/holdout.txt`（評測根的 `split/`）：只放 **CC0** 集合的 id，repo 內有
  一份 `testdata/eval/bopomola/split/holdout.txt`，`prepare-root.sh` 會複製到根。
- `split/holdout-nd.txt`：`moedict`／`sw` 是 CC BY-ND，它們的 id 清單只在本機、
  不進版控，跟 `variants.tsv` 同一個原則（`.gitignore` 有擋）。
- 缺 CC0 清單時 `--split` 直接報錯；有 BY-ND 集合但缺本機清單也報錯，不會
  悄悄把它們算進 tune。清單裡有已載入集合卻不存在的 id 也會報錯（題庫換版
  要重新產生切分）。

產生與核對：

```sh
scripts/eval/split.sh                      # 產生到 <repo 上一層>/eval/bopomola/split
scripts/eval/split.sh --root <root> --update-repo   # 同步 repo 內的 CC0 清單
```

`--update-repo` 之後要 commit `testdata/eval/bopomola/split/holdout.txt`；
CI 比對不依賴它執行，但切分可重現性要靠這份檔。

### 怎麼跑

```sh
ht-cli bench --root <root> --split tune      # 調參：只看這一邊
ht-cli bench --root <root> --split holdout   # 驗收：只跑一次
ht-cli bench --root <root> --split all       # 全部；與不給 --split 相同
ht-cli bench --root <root>                    # 預設 all，輸出與舊版逐位元組相同
```

表格摘要會多一行 `split: holdout (n=231)`；JSON 只在 `tune`／`holdout` 時多
`"split": {"name": …, "n": …}`。`--split all` 與不給旗標完全同一個輸出。

一次跑完兩邊並比較：

```sh
scripts/eval/holdout.sh --root <root> --out /tmp/after --before /tmp/before --label lm-ship
```

沒有 `--before` 時只輸出本次數字；`--before` 指到改動前同一 root、同一 split
的輸出目錄（要有 `tune.rowstats`／`holdout.rowstats`），腳本會對兩邊各呼叫
`stats.py compare`。

### 重切後的數字（BLOCKED）

重切前量到的 holdout 數字（例如 top1 74.0%）是舊切分的成員、且已用於
調參觀察，**不是盲測**，也不能與新切分直接比較。新切分的 bench 數字
需要完整評測根（含 BY-ND 集合與產生讀音）才能重跑；目前無資料根，
**bench 重跑 BLOCKED**，待取得評測根後用 `--split tune|holdout` 各跑
一次並更新本頁與 `docs/port/decoder.md`／`docs/lm-rebuild.md` 的數字。

### 流程規則

- 調參（門檻、剪枝、權重）只看 tune；holdout 不看、不挑參數、不因 holdout
  變差改回 tune。
- 要宣稱改善：用 `--split holdout` 跑一次，附 `stats.py compare` 的 McNemar p
  值與 Δtop1／ΔCER 區間，並註明基準是哪一版。
- holdout 的 `n=231`，一題約 0.43pp；小差異本來就分不出來，看區間與 p 值。
- **CI 不跑 holdout**：CI 沒有 CC BY-ND 題庫，也沒有必要；gate 維持現狀。
  holdout 由沒參與調參的人（或另一個 agent）在驗收時跑。

### 已知限制

1. `dev/existing` 與 `trap`＋`daily` 的句子重疊（見「已知限制」第 2 點），
   切分是**按列**不是按句子；同一句可能在兩個集合各出現一次、落在不同邊。
2. 切分只保證「調參沒看過 holdout 的列」；`dev/*` 與 `trap`／`daily` 的來源
   風格相近，holdout 不是完全獨立的分布外測試。
3. 改題庫（新增／刪除列）會讓列號與 hash 排序改變；換版就要重新產生清單並
   重跑基準，不要拿舊 rowstats 直接比。


## 判準：v1／v2 與逐列可接受答案

`bench` 的對錯判準分三層，對齊 BopoMola `docs/spec/evaluation.md`
§1.3／§3.5／§3.7；候選只要通過任何一層就算對：

1. **L1 寬鬆對照**（判準 v1，預設）：單字對照＋`variants.tsv` 最長匹配。
2. **L2 合法寫法表**（判準 v2）：L1 之後再套 `forms.tsv`：詞對（`word` 行）由左
   至右最長匹配、單趟；單字對（`char` 行）看該位置的讀音，音節數與字數不同時
   （例如含英數）只套詞對。
3. **L3 逐列可接受答案**：`accept/<集合>.tsv`，一列多個正解，命中任一即算對。

```sh
ht-cli bench --judge v2                    # L1＋L2
ht-cli bench --accept <dir>                # L1＋L3（可與 --judge v2 併用＝L1＋L2＋L3）
ht-cli bench --judge v2 --accept <dir>     # 三層全開
```

- 不給 `--judge`／`--accept` 時判準是 v1，輸出（表格與 `--json`）與加旗標前
  逐位元組相同；`--judge v1` 與預設相同。
- 路徑：`HT_VARIANTS`／`HT_FORMS`（空字串等於沒設），預設由共用資料根推到
  `ref/bopomola/eval/variants.tsv`、`ref/bopomola/eval/forms.tsv`。缺檔、不是
  UTF-8、壞行或重複鍵都是錯誤（不靜默退回 v1）。
- `--accept <dir>` 讀目錄下所有 `*.tsv`，`*.doubt.tsv` 略過。檔名（去 `.tsv`）
  對應集合名稱的最後一段（`user-typing.tsv` → `dev/user-typing`）；對不上任何
  集合的檔（例如 `dev302.tsv`，本 baseline 沒有 dev302 這個集合）略過並在
  stderr 提示。
- accept 檔每行 `列號<TAB>列 SHA-256<TAB>可接受整句<TAB>依據`。列號是題庫檔
  的列序（與 `ht_eval::load_pipe` 相同），SHA-256 是該列原文（不含換行）的雜湊；列號
  不存在或 SHA-256 對不上（題庫改過）就報錯。可接受句子照目前判準正規化
  （v2 時同樣套 L1＋L2）。
- JSON 在 `--accept` 時多 `"accept"`（句數、列數、只靠 accept 才算對的 top-1）
  與每個集合的 `"accepted"`；`--judge v2` 時多 `"judge_version": "v2"`。判準行
  （表格第一段）也會換成 v2 的說明。
- 兩個表與 accept 檔都是 CC BY-ND／只在本機，不進版控；`git status` 不該出現
  它們。

### 目前數字（1151 題，`build-zh`＋bigram，2026-12-12）

| 判準 | top1 | top5 | top10 | oracle@32 | OOV | CER |
|---|---:|---:|---:|---:|---:|---:|
| v1 | 79.4% | 95.7% | 96.9% | 98.3% | 1.7% | 3.47% |
| v2 | 79.6% | 95.7% | 96.9% | 98.3% | 1.7% | 3.45% |
| v1＋accept | 79.4% | 95.7% | 96.9% | 98.3% | 1.7% | 3.47% |
| v2＋accept | 79.6% | 95.7% | 96.9% | 98.3% | 1.7% | 3.45% |

v2 比 v1 多對 2 題（`learn/cases/28` 祕→秘、`moedict/169` 晒→曬，都是 forms 的
單字對）。目前 repo 的 accept 檔只有 `dev302`（本 baseline 沒有這個集合）、
`user-typing`（0 句）與 `user-reported`（2 句）能對上已載入的集合。那 2 列在
v1 的排名不同：`dev/user-reported/35` 的正解只排第 2（top-1 是「的是站這麼低了
嗎」），可接受句「的市占這麼低了嗎」也沒進 top-1；`dev/user-reported/126` 的正解
是 top-1，可接受句「影片同時作」排第 2。兩列都不是靠 L3 才算對，所以 accept
四組的差仍是 0。

## 怎麼跑 baseline

```sh
cargo run -p ht-cli -- bench            # 表格輸出（預設寬鬆對照，判準 v1）
cargo run -p ht-cli -- bench --exact    # 改動前的精確比對
cargo run -p ht-cli -- bench --judge v2 # 寬鬆對照＋合法寫法表（forms.tsv）
cargo run -p ht-cli -- bench --accept <參考根>/bopomola/eval/accept
cargo run -p ht-cli -- bench --json     # JSON 輸出
cargo run -p ht-cli -- bench --top 32   # oracle@N 的深度（預設 32）
cargo run -p ht-cli -- bench --split tune      # 調參：只看 tune 切分
cargo run -p ht-cli -- bench --split holdout   # 驗收：holdout 切分
cargo run -p ht-cli -- bench --rowstats /tmp/bopomola.rowstats  # 逐列統計
cargo run -p ht-cli -- bench --data <資料根>/build-zh  # 指定資料包
```

引擎資料預設用資料根目錄的 `build-zh`（完整詞庫）＋`build-zh-bigram/lm.bin`；缺少時
退回 golden 固定詞庫並提示。`--data <詞庫>` 時若同層有 `<詞庫>-bigram/lm.bin` 會接上
（`build-zh/lm.bin` 只有 unigram，載入器會拒絕）；`build-zh-merged` 這類自帶 bigram
的資料包則直接用它的 `lm.bin`。`trap`／`daily`／`moedict` 的讀音快取缺少時該集跳過並提示。

## 指標定義

- **正確率（top-1）**：候選第一項與正解相等。預設是**寬鬆對照**（見下）；
  加 `--exact` 回到改動前的精確比對。
- **top-5**：正解出現在前 5 個候選（歷史相容欄位）。
- **top-10**：正解出現在前 10 個候選；TSF 候選窗一頁 10 格
  （`DEFAULT_ROWS = 10`），所以第一頁命中率＝top-10。
- **oracle@N**：正解出現在前 N 個候選（N＝`--top`，預設 32）。
- **OOV 比例**：正解不在前 N 個候選（＝1－oracle@N）。這是「引擎在前 N 名內無法讀到
  正解」的代理，**不是**「讀音不在詞庫」的嚴格 OOV。
- **平均候選排名**：正解在候選列表中的第一次出現位置（1 起算）的平均；只對有找到的
  案例計算，找不到案例另外計入 OOV。
- **CER**：Σ錯字數 ÷ Σ正解字數（就是 `--rowstats` 的後兩欄），印成百分比、小數 2 位。

## 使用者負擔指標：`ht-cli replay`

`bench` 是 stateless：一個讀音丟進 `ZhConverter::nbest`，只看候選排名。
`replay` 走引擎實際路徑：`load_engine_data` → `EngineData::session_config`
→ 逐音節 `Session::press`，看使用者實際看到的第一名顯示。量的是「要選幾次字」
與「省下多少鍵」。

```sh
# 目前的資料根；1151 題（release 約 45 秒）
cargo run --release -p ht-cli -- replay \
  --root <評測根> \
  --per-case /tmp/replay.percase.tsv \
  --rowstats /tmp/replay.rowstats

# 對照舊 lm（只換 lm，詞典用目前 build-zh；會用舊 lm 的 unigram 重建詞典成本）
cargo run --release -p ht-cli -- replay \
  --root <評測根> \
  --lm <舊資料根>/build-zh-bigram/lm.bin
```

`replay` 預設重用同一個 `Session`（每題 `Session::reset()`；不送出、不寫學習，
`committed` 恆為空）；`--no-reuse` 每題重開。`reuse_matches_reopen` 單元測試抽
`dev/user-typing.txt` 前 10 題，逐欄比對重用與重開的 `picks`／`keystrokes`／
`gold_len`／`top1_ok`／`oov`／顯示字串。日文神經模型預設關閉（`HT_JINEN=off`），
zh-select 預設關閉；`--select-model on` 才開。

### 定義（可稽核）

1. 一題的讀音逐音節轉成按鍵（`Keyboard::standard()`；一聲用 Space，聲調鍵也算），
   全部按進 `Session`；讀音鍵數記為 `reading_keys`。
2. 打完最後一鍵後讀 `Session::preedit()`，這是第一名顯示。
3. `gold_len`：正解去掉標點（`，。？！：、；` 與 ASCII 對應）後的 Unicode 純量值
   個數；與 BopoMola 的「每百字」一致，分母不計標點。
4. `picks`：第一名顯示與正解**逐字比**，同一位置不同或短的一邊缺字就算一次；
   判準（預設寬鬆對照，`--exact` 精確比對）下算對的列是 0。標點在比較前兩邊都
   去掉。每個不同的字算一次「選字」，選字鍵以 **1 鍵** 計；方向鍵、開窗、翻頁
   不計（見限制）。
5. `keystrokes = reading_keys + picks`。Enter 不計，因為基準與實際兩邊都有。
6. `kyss = 1 − Σkeystrokes ÷ Σ(reading_keys + gold_len)`。分母是「逐字選字」基準：
   每個字打完整讀音＋選第一個候選一次；整句解碼省下的就是每字那次選字鍵。
7. `top1_ok`：第一名顯示在判準下等於正解。
8. `oov`：`top1_ok` 為假，且正解不在最後一次的候選清單（深度 `--top`，預設 32）
   裡。這是 oracle@N 的相反，和 `bench` 的 OOV 同義；候選清單是引擎最後顯示的
   那一份（含整句候選與尾端詞候選）。
9. `picks_per100 = Σpicks ÷ Σgold_len × 100`。

`--per-case FILE` 輸出逐題明細（TSV，沒有句子或讀音內容）：

```
set	id	picks	keystrokes	gold_len	top1_ok	oov
dev/user-typing	dev/user-typing/1	0	38	12	1	0
```

`--rowstats` 仍是既有格式（`列號\t對錯\t錯字數\t正解字數`），**不含 picks**；
picks 只在 `--per-case`。

### 與 BopoMola 的對照

BopoMola 的 replay 指標（`docs/spec/evaluation.md` §4.6）：

- `picks`：**改選次數**，用 `--correct` 實際模擬「移游標→開窗→翻頁→按數字鍵」，
  一個詞級候選可以一次修好多個字；`picks_per100` 的分子是改選次數，分母是正解
  字數（不計標點）。
- `kyss`：`Σideal ÷ Σactual`（理想鍵數÷實際鍵數）；`ideal` 是讀音鍵＋1 Enter，
  `actual` 是打字＋改選（游標、開窗、翻頁、數字、Enter）。標點算一鍵。

這裡的差異（刻意簡化，因為 `Session` 沒有公開的候選視窗模擬 API）：

| 項目 | BopoMola replay | `ht-cli replay` |
|---|---|---|
| picks 單位 | 一次改選（可修多字） | 一個不同的字 |
| 選字鍵 | 游標＋開窗＋翻頁＋數字 | 固定 1 鍵 |
| 分母 gold_len | 正解字數，不計標點 | 同左 |
| kyss | ideal ÷ actual | 1 − actual ÷ 逐字選字基準 |
| OOV | oracle@N 的反面 | 最後候選清單的 oracle@N 反面 |

所以兩邊的 `picks_per100`／`kyss` **不能直接比大小**；同一個引擎版本內看趨勢、
或和同一個 `replay` 的前一版比，才有意義。

### 目前資料根（1151 題，release，2026-12-12）

| 集合 | n | picks/100 | kyss | top1 | OOV | CER |
|---|---:|---:|---:|---:|---:|---:|
| dev/user-typing | 76 | 0.66 | 0.2372 | 94.7% | 3.9% | 0.66% |
| dev/user-reported | 203 | 6.75 | 0.2262 | 59.6% | 17.2% | 6.75% |
| dev/existing | 109 | 3.47 | 0.2347 | 82.6% | 9.2% | 3.47% |
| dev/homophones | 165 | 2.21 | 0.2355 | 83.6% | 12.1% | 2.21% |
| dev/oov | 25 | 2.16 | 0.2357 | 88.0% | 0.0% | 2.16% |
| sw/sensitive-reading | 11 | 15.00 | 0.2024 | 72.7% | 18.2% | 15.00% |
| probe/s2r-probe | 83 | 2.17 | 0.2411 | 85.5% | 9.6% | 2.17% |
| learn/cases | 70 | 2.31 | 0.2345 | 85.7% | 11.4% | 2.31% |
| trap | 64 | 3.97 | 0.2360 | 82.8% | 9.4% | 3.97% |
| daily | 45 | 2.78 | 0.2332 | 82.2% | 11.1% | 2.78% |
| moedict | 300 | 3.85 | 0.2314 | 79.7% | 9.7% | 3.85% |
| **總計** | **1151** | **3.50** | **0.2332** | **79.1%** | **10.9%** | **3.50%** |

同一份資料下 `bench`（stateless）的 top-1 是 79.4%，`replay` 是 79.1%；差 3 列
（`dev/user-reported/120`、`dev/homophones/56`、`dev/homophones/57`）；前兩列是
顯示錯、正解對（「一件」→「一鍵」、「問道」→「問到」），第三列是顯示「問到」、
正解「問道」。這是引擎整句路徑與
stateless `nbest` 的既有差異（候選剪枝／即時顯示路徑），不是評分器不同；兩者都用
同一份寬鬆對照。

### 舊 lm 對照（`attic/lm-before-exclude`，lm SHA-256 `8e517a75…`）

1151 題的彙總**完全相同**：picks/100 3.50、kyss 0.2332、top1 79.1%、CER 3.50%。
唯一差異是 `moedict/293` 的 `oov` 從 0 變 1，所以 OOV 10.9% → 11.0%。逐題
`--per-case` 只有這一列不同。

「一店回到前五」在這份 1151 題裡**沒有對應的列**（全集沒有「一店」）。另外用單題
探針跑引擎路徑：讀音 `ㄧˋ ㄉㄧㄢˋ`、正解「一店」時，目前 lm 的第一名是「譯電」、
「一店」在第 5 名；舊 lm 的第一名也是「譯電」、「一店」掉到第 6 名（和
`zh_reading_rules` 的「一店掉到第 6 名」訊號一致）。用 `replay --top 5` 跑這個
迷你根：

| lm | picks | keystrokes | top1_ok | oov |
|---|---:|---:|---:|---:|
| 目前 | 2 | 8 | 0 | 0 |
| 舊 | 2 | 8 | 0 | 1 |

也就是說：

- **picks_per100 與 kyss 分不出「一店」在第 5 名還是第 6 名**：選字只算「第一名
  不是正解」的次數（兩邊都是 2），不看正解在候選清單的第幾名，也不計方向鍵、
  開窗與翻頁距離。
- `oov` 只有在正解掉出 `--top` 名時才變動；用 `--top 5`（和
  `zh_reading_rules` 的候選深度一致）量時，目前 0、舊 1。用預設 oracle 深度 32
  量時兩邊都是 0，因為第 6 名仍在 32 名內。
- 這個 LM 對照在 1151 題上沒改動任何一列的第一名；若要量「回到前五」，需要一個
  真的含該詞的列，或另加 rank-aware 的指標（平均排名／oracle@N；`bench`
  已經有）。

### 這個指標不涵蓋什麼

- **候選排名距離**：picks 一次就是 1 鍵；第 2 名與第 30 名同價。要量排名請另報
  平均排名／oracle@N。
- **方向鍵與翻頁**：不計游標移動、開窗、翻頁；真實按鍵數會更多，`kyss` 是高估的。
- **改字的編輯距離**：picks 用逐字位置，不模擬 Levenshtein 對齊；一個詞級候選
  一次修好兩個字時仍記 2 次。
- **學習與前文**：不重播 `learn/cases.tsv` 的學習模擬，也不把 `前文|` 餵進
  `Session`（`Session` 沒有公開的左文注入；`committed` 只能靠送出累積）。baseline
  與 `bench` 一樣是零前文。
- **標點**：語料的讀音欄沒有標點；`sets/trap.txt`、`sets/daily.txt` 各 1 列的正解
  有標點，`gold_len` 與 picks 都去掉它，top1 仍照原字串比，可能因此算錯（已知 2 列）。
- **神經重排**：zh-select 預設關閉（與 `bench` 相同），所以不是 App 的完整
  出貨排序；`--select-model on` 可開，但模型與執行環境要一致才可比。

## 寬鬆對照（lenient）

規則照 BopoMola `docs/spec/evaluation.md` §1.3，`crates/ht-eval/src/lenient.rs`：

1. 先套單字對照：`她妳它牠嘗周臺裏 → 他你他他嚐週台裡`。
2. 再套異體字表：每行 `異體<TAB>標準形`，由左至右**最長匹配**，每個匹配換成標準形。
3. 候選與正解各套一次再比；top-1、top-5、top-10、oracle 與平均排名都用同一個判準。

`variants.tsv` 的路徑讀環境變數 `HT_VARIANTS`（空字串等於沒設）；沒設時用
`<共用資料根>/ref/bopomola/eval/variants.tsv`（`<共用資料根>` 由 git 共同目錄推出，
通常是主 repo 的上一層）。檔案不存在、不是 UTF-8、壞行或重複鍵都是**明確錯誤**，
不會靜默跳過。表是 CC BY-ND 3.0 TW，**只在本機、不進版控**，repo 與測試 fixture
都不放。

`--exact` 完全跳過這一步，評分回到改動前的精確比對（也不讀表），方便新舊對照。
換成 lenient 後分數會變高（同義寫法不再算錯）；同一份資料下兩組都要報。

## 逐列統計（rowstats）

`ht-cli bench --rowstats FILE` 輸出每列一行
`列號<TAB>對錯<TAB>錯字數<TAB>正解字數`：

- 列號從 1 起，跨所有評測集連續編號（跳過的列不計）。
- 對錯依判準（預設寬鬆對照，`--exact` 時精確比對）。
- 錯字數：對的列是 0；錯的列是**選出的句子與正解原字串**的 Levenshtein 距離
  （單位是 Unicode 純量值）。
- 正解字數：正解句子的 Unicode 純量值個數。
- 檔內只有 ASCII 數字、tab 與換行，沒有任何文字；整份檔由
  `ht_eval::format_rowstats` 這一個純函式寫出。

`--rowstats` 可以和 `--exact`、`--json` 併用；`tools/evalstats.py compare` 之類的
配對比較工具可以直接吃這個格式。

## 已知限制

1. **forms 判準未實作**：這裡只有 BopoMola 判準 v1（單字對照＋`variants.tsv`）；
   `forms.tsv`／`forms-extra.tsv` 的合法寫法表（判準 v2）還沒接進來。
2. **existing.txt 與 trap＋daily 重疊**：`dev/existing.txt` 的句子集合與 `trap`＋`daily`
   完全相同（109＝109），但讀音標記不同（existing 用 BopoMola 原有讀音，trap／daily
   用 `to_syllables` 產生）。兩邊都評，重疊列為已知限制。
3. **learn/cases.tsv 只評讀音→句子**：`group`／`kind`／`same_ctx` 是 BopoMola 學習模擬
   的分類欄；baseline 只做讀音→句子比對，不重現學習模擬。
4. **colloq-probe-words.tsv 未評分**：口語詞表（詞、位置、改法、來源），不是
   讀音→句子對；CC BY-ND 3.0 TW（教育部），本機取得、不進版控，baseline 不評分。
5. **神經重排未接入**：baseline 用純統計排序（`ZhConverter::new`，空的 PersonalStore），
   不接選字模型，確保可重現。

## 顯著性比較：`scripts/eval/stats.py`

`compare` 讀兩份 rowstats（格式見 `eval-lenient`：`列號\t對錯\t錯字數\t正解字數`），
印 Markdown 表頭加一行；`mde` 算「在這個列數下，淨值要多大才分得出和 0 的差別」。

```sh
python3 scripts/eval/stats.py compare before.rowstats after.rowstats --label dev302-chat
python3 scripts/eval/stats.py compare before.rowstats after.rowstats --net
python3 scripts/eval/stats.py compare a.rowstats b.rowstats --ci 0.90 --cluster clusters.txt
python3 scripts/eval/stats.py mde --discordant 38 --alpha 0.05 --power 0.8
python3 scripts/eval/stats.py mde --base before.rowstats --cand after.rowstats --alpha 0.05
```

- `compare` 的欄位：n、兩邊 top1、改對（基準錯新對）／改壞（基準對新錯）、精確
  McNemar p（只看改對與改壞，二項分布 1/2 雙尾）、兩邊 CER（Σ錯字數 ÷ Σ正解字數，
  百分比），以及配對 bootstrap（預設 10000 次、seed 20261008）的 Δtop1（列）與
  ΔCER（百分點）區間（新 − 基準）。
- `--net` 多三欄：淨值＝改對 − 改壞、改壞率＝改壞 ÷ n、改壞數的 95% 精確 Poisson
  單尾上界（Garwood：P(X ≤ 改壞數 | λ) = 0.05 的 λ）。小集合的改壞率只能當點估計，
  所以同時報上界。
- `--ci L` 改 bootstrap 區間水準（0.5–0.999，預設 0.95），表頭跟著寫。
- `--cluster FILE` 每列一個叢集代號，bootstrap 以叢集為單位重抽（同一則訊息、
  同一段發言的列一起抽），標籤加 `(clustered, M clusters)`；McNemar 不變。每列
  各自一叢集時等於逐列 bootstrap。
- `mde` 印雙尾精確 McNemar 在 α 下檢定力達到 power 的最小淨值（與 D 同奇偶；
  D 列按 `Binomial(D, (D+淨值)/(2D))` 分兩邊）。沒有淨值達得到時印
  `no net reaches the power`。給 `--base`／`--cand` 時 D 是對錯欄不同的列數。
- 錯誤輸入（列數不同、列號不對齊、欄位非 ASCII 數字、對錯不是 0/1、兩邊正解字數
  不同、正解字數總和 0、`--ci` 超出範圍、`--cluster` 代號數不符）在 stderr 印
  `stats: …` 並以 1 結束。標籤裡的 `|` 會轉成 `\|`。

同輸入、同參數的輸出逐位元組相同（固定 seed），可以直接貼進報告或 CI 比對。

### 與 BopoMola 的關係

統計定義與程式結構**衍生自** BopoMola 的 `tools/evalstats.py`（Apache-2.0，commit
`b310201`；規格 `docs/spec/evaluation.md` §2.3–2.5）。本 repo 的
`scripts/eval/stats.py` 是它的衍生作品，已修改：改名為 `scripts/eval/stats.py`、
`mde` 拆成 `mde`／`mde_power`／`_mcnemar_rejects`、`main` 改成 `stats:` 的
ValueError 錯誤路徑、docstring 與註解改寫成中文。

Apache-2.0 與本專案的 AGPL-3.0-only 相容（Apache-2.0 可併入 GPLv3／AGPLv3）。
依 Apache-2.0 的條件，散布時保留出處、授權全文與變更說明：見
`legal/THIRD-PARTY-NOTICES.md` 的 L-35 與 `legal/licenses/Apache-2.0.txt`
（與 OpenCC、GPUI 共用同一份全文，沒有放第二份）。

測試時把上游腳本當對照 oracle 呼叫：同一組 rowstats、同一組參數，兩邊 `compare`
的 stdout 必須逐位元組相同（浮點值因此也完全一致）。上游只在本機被呼叫，不
import、不隨 repo 散布。沒有 ref repo 時對照測試跳過；CI 上的守門靠**已知答案
測試**（McNemar 已知值、Garwood 上界、MDE 暴力窮舉、固定 seed 重現），oracle
逐位元組對照只在本機跑。

```sh
python3 -m unittest discover -s scripts/eval -p 'test_*.py'
python3 scripts/eval/test_stats.py
```
