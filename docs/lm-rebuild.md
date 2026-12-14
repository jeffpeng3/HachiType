# 注音基底 LM 與 shadow 資料包重建

這頁記錄「BC13_max12」這顆注音語言模型與上層 shadow 資料包（`build-zh/`＋
`build-zh-bigram/`）的可重現配方。目的：任何人拿到同一份來源資料，都能重建出
位元組相同的 `lm.bin`，並用 SHA-256 核對。

## 0. 調參與驗收切分（holdout）

1151 題已按集合分層切成 **tune（920）** 與 **holdout（231）**，固定 seed
`20261212`，hash 為 FNV-1a＋splitmix64 混雜（2026-12-14 重切；舊切分
連號群聚）；切分方法、清單位置與腳本見 `scripts/eval/README.md`
（「調參與驗收切分」）。重切前的 holdout 數字（如 74.0%）非盲測、與新
切分不可直接比較；新切分 bench 重跑待完整評測根，BLOCKED。

- 本頁後面的分數是**切分之前**、對全部 1151 題量的；拿來重現 LM 可以，拿來
  宣稱「這次調參有改善」不行。
- 調參（例如下面的 `-prune-mu`、`-bigram` 混權、`--pseudo-low`、`--bigram-exclude`／
  `--bigram-exclude-file`）
  只看 `--split tune`。
- 驗收用同一份程式與資料跑 `--split holdout`，並附
  `scripts/eval/stats.py compare` 的 McNemar p 值與 Δ 區間；一次跑完兩邊用
  `scripts/eval/holdout.sh`。
- CI 不跑 holdout（CI 沒有 CC BY-ND 題庫），維持現狀。

**外部參照**：`0c-compile` 與它的 `data/` 來源目錄不在這個 repo；本頁的路徑
一律用變數表示，執行時由操作者提供，repo 不依賴任何開發機路徑。

```sh
COMPILE=/path/to/0c-compile          # 外部工具（0c 資料管線）
COMPILE_DATA=/path/to/0c-ime/data    # 外部來源：lexicon/、lm/、ja/、english/
BOPOMOLA_LM=/path/to/bopomola/data/lm  # 外部：BopoMola release 的 bigram.sjlm
DATA=/path/to/hachitype-data         # 資料根（見 docs/data-ledger.md）
OUT=$PWD/build-lm                    # 輸出目錄（可以在 repo 外）
```

## 1. 基底 LM：`0c-compile`

BC13_max12 的完整參數（`options` 也記在產物的 `manifest.json`）：

```sh
"$COMPILE" -data "$COMPILE_DATA" -out "$OUT/base" \
  -unigram 'mcbopomofo=2,0c_collect=1' \
  -unigram-fallback 'chewing-v4,zhwiki' \
  -alpha 0.5 -fallback-scale 0.25 \
  -bigram 'bopomola=1,chewing-v4=3' \
  -bigram-max 12000000 \
  -prune-mu 0.7 -prune-by entropy \
  -max-variants 4 \
  -rare 'cns11643,mcbopomofo-rare'
```

四個關鍵旗標（改動任何一個都會得到不同的 `lm.bin`）：

| 旗標 | BC13_max12 | 作用 |
|---|---|---|
| `-bigram` | `bopomola=1,chewing-v4=3` | bigram 來源與混權；來源檔是 `$COMPILE_DATA/lm/bigram/<ID>.tsv` |
| `-bigram-max` | `12000000` | 熵剪枝後保留的 bigram 上限（0＝不剪枝）。BC13_max12 剪枝前 13,295,511 |
| `-prune-mu` | `0.7` | 剪枝時假設的執行期內插權重 μ。實測 `-prune-mu 0` 與 0.7 位元組相同（0 視為未設定） |
| `-alpha` | `0.5` | unigram 平滑的虛擬次數（`UnigramAlpha`） |

其餘旗標照上表；`-inherit/-neutral/-polyphone/-yibu/-relative-readings` 都用
預設 `true`。

核對點（整份檔案的 SHA-256）：

```
base/lm.bin       7a971c79598f1a7c2b044c6d3eee284a4af000e6cf5bc22315e5d11e6eefce95
base/lexicon.bin  46721ccb95e55c7fc36abd3a351f9191eef087e47bd30b580c5711c05dc30f57
```

### 1.1 `phrase.occ` 如何進入 base LM

`-unigram 'mcbopomofo=2,0c_collect=1'` 的 `mcbopomofo` 欄不是 BPMFMappings
的詞數，而是 McBopomofo `Source/Data/phrase.occ` 的自由次數。這一步在 repo
外的 0c 資料管線完成：

1. 上游 `openvanilla/McBopomofo` pin
   `a5ad2e94a173d6721b9d52e60f4d0266251a76ba`，檔名 `Source/Data/phrase.occ`，
   大小 1,768,276 bytes，SHA-256
   `dcd11597090b2bef88fb385bdd567e235ccd916728c84b8d0d3f8069ccfc7b8d`，
   授權 MIT（Copyright (c) 2011-2026 Mengjuei Hsieh et al.）。
2. 前身 `0c-import` 讀入 phrase.occ → `importer.FreeCounts` 由長到短扣除
   子字串覆蓋 → 寫出 `counts-mcbopomofo.tsv`；`0c-import -apply` 把同一批
   次數寫回 `data/lm/unigram.tsv` 的 `mcbopomofo` 欄。
3. `0c-compile -unigram 'mcbopomofo=2,0c_collect=1'` 依 per-source 正規化混合，
   編進 `lexicon/base/lm.bin`；上面的核對點 `base/lm.bin 7a971c…` 就是含這
   一欄的結果。
4. `zh-lexmerge` 只讀 `lexicon/base/lm.bin`，不讀 phrase.occ；所以 repo 內
   `grep phrase.occ` 只找到 README／NOTICE，不代表它沒被使用。

格式重點：

- 兩欄、空白分隔：`詞面 次數`；無表頭。
- key 只有詞面；讀音另取 `BPMFMappings.txt`（詞）與 `BPMFBase.txt`（單字）。
- 161,806 列；161,803 個相異詞面（3 個重複）。
- 54,426 列次數 0；47 列非漢字（注音、`〇`、日文假名等），匯入端跳過。
- 次數是子字串計數，不能直接當斷詞後詞頻；`FreeCounts` 例：`的`
  615,175→480,041、`是` 236,262→101,617。
- `lm/unigram.tsv` 的 `mcbopomofo` 欄有 105,633 個正值；其中 105,624 與
  FreeCounts 完全相同、5 個 ±1（`松`、`二`、`子`、`四`、`菜`）、4 個只在
  欄位裡。4,534 個詞沒有 `0c_collect` 次數，靠這一欄取得 T1 頻率。

實驗（1151 題，base pack；只差 unigram 來源，lexicon／bigram 相同）：

| 變體 | top1 | CER |
|---|---:|---:|
| `mcbopomofo=2,0c_collect=1`（現況） | 913/1151 = 79.32% | 336/9590 = 3.50% |
| 去掉 mcbopomofo（`0c_collect=1`） | 890/1151 = 77.32% | 370/9590 = 3.86% |
| 只留 1,000 個 no-0c 詞的 mcbopomofo | 910/1151 = 79.06% | 336/9590 = 3.50% |

- 現況 vs 去掉：37 題由對變錯、14 題由錯變對，McNemar 二項 p=0.0018。
- 現況 vs 1,000 筆：34／31，p=0.80；1,000 筆只是訊號探針，不能取代完整欄位。
- 結論：phrase.occ 已在 base LM 使用，**不要再把它當新資料源加一次**。
  要調 `mcbopomofo` 權重只能看 `--split tune`；這次只證明「有比沒有好」，
  沒有證明 `2` 是最佳值。

## 2. shadow 資料包：`zh-lexmerge`

`zh-lexmerge` 是 repo 內的開發用 bin（`required-features = ["dev"]`，不進
release pack）。它讀 `<資料根>/lexicon/base/`（上一步的產物）＋
`<資料根>/lexicon/{chars.tsv,words.tsv,sources/ledger.tsv}`＋BopoMola 來源，
輸出 `lexicon.bin`、`lm.bin`、`manifest.json`、`report.txt`。

先把資料根換成「基底是剛編好的 pack」：`<資料根>/lexicon/base/` 放上
`lm.bin`、`lexicon.bin`、`manifest.json`（都來自 `$OUT/base`），其餘
`chars.tsv`、`words.tsv`、`sources/`、`opencc/` 用原本的資料根。

```sh
cargo build --release -p ht-cli --features dev --bin zh-lexmerge

./target/release/zh-lexmerge \
  --data "$DATA" --out "$OUT/build-zh" \
  --score-from-lm --pseudo-low 1e-7 \
  --bigram-exclude '藝=店'
```

- `--score-from-lm`：B+ 模式，新詞分數以我們的 unigram 為準。
- `--pseudo-low <0..=1>`：T2／T3 新詞的 unigram 佔位值。
  - `1e-7`＝預設值，也是**目前出貨**的值；讓 T2／T3 詞面留在 LM 裡、落在候選
    截斷線內（345,519 個佔位詞）。
  - `0`＝不寫 T2／T3（引擎用 UNSEEN）。這是 2026-12-11 之前的 tier 政策①，
    已不再出貨（見下面的歷史錨點）。
  - 兩者的實測差異（1151 題 lenient）：top1／top5／top10 與 CER 相同；
    `1e-7` 的 val oracle 453、oov 7（`0` 是 452／8），全部 oracle 1132、oov 19
    （`0` 是 1131／20）。原因是 UNSEEN（1e-8）換成 1e-7 時，內含**一個** T2／T3
    字的候選成本固定降 2303＝`ln(10)×1000`，所以 `0 → 1e-7` 會讓這類複合詞各降
    2303（ji3su3 的 `伲` 19624 → 17321 就是這個）。
- `--bigram-exclude`：見 §3.1。目前固定排除 `藝=店` 一對，理由：
  - `藝|店` 在 bopomola 只有 10 次，只支撐 `藝店` 這個雜訊複合詞。
  - 在 `ㄧˋ ㄉㄧㄢˋ` 它把 `藝店` 推到 18451（第 5 名），把 `一店`（18853）擠到
    第 6 名——5 格視窗看不到。
  - 砍掉這一對後 `藝店` 變 21479（第 15），`一店` 回到第 5；`一店` 自己的成本
    18853 **沒動**。
  - 1151 題 lenient 的 tune／val 五項與 CER（0.034724）**逐題不變**：這個修正只
    動 5 格視窗邊緣的名次。
- 產物就位：`lm.bin` 放 `<out>-bigram/lm.bin`（與 `build-zh/` 同層），
  `lexicon.bin`、`manifest.json`、`report.txt` 留在 `<out>/`。

核對點：

```
正式配方        lm.bin  ed41faf9459230c06cf8b244010429e51bb551ee4a85a09aedac3377a712609a
                60,423,865 位元組、bigram 11,999,999（只少了 藝|店 一筆）
                lexicon.bin 5956a7d7…（21,789,146 位元組，與沒有排除時相同）
歷史（無排除）  --pseudo-low 0     lm.bin 8e517a75b40b6c6b74bbf063adbde6749083057e1e3a47ba49f6c5ce46058bcd
                                  53,433,197 位元組
                --pseudo-low 1e-7  lm.bin 7df0177d4d6da57c1655d46b24ba1864bace4bfecbea0296431c7a5f51861561
                                  60,423,869 位元組（多了 345,519 個佔位詞）
```

`manifest.json` 的 `counts.lm_words`＝LM 的 unigram 詞數、`counts.bigrams`＝
bigram 數；`options.PseudoUnigramT2T3`／`options.PseudoUnigramPolicy` 會記下
佔位政策。

## 3. 低頻 bigram 剪枝（量測用旋鈕）

`zh-lexmerge` 另外可以丟掉尾巴的 bigram：

```sh
./target/release/zh-lexmerge --data "$DATA" --out "$OUT/build-zh" \
  --score-from-lm --pseudo-low 1e-7 \
  --bigram-min-count 11 \
  --bigram-counts /path/to/bopomola-counts.tsv
```

- `--bigram-min-count <N>`：預設 `0`（不砍，輸出與不加旗標逐位元組相同）。
- 次數來源是 BopoMola 的整數 pair 次數（`前詞\t後詞\t整數次數`）。
- **只砍有列在次數檔、且次數 < N 的 bigram**；沒有列出的 pair（chewing-v4
  獨有）保留——那份檔案沒有它們的次數，不能當成 0 次砍掉。
- N 與實際砍掉的筆數會寫進 `manifest.options.BigramMinCount`／
  `BigramPruned`／`BigramCountsSha256` 與 `report.txt`。

### 3.1 明確排除單一 pair（外科手術版）

```sh
./target/release/zh-lexmerge --data "$DATA" --out "$OUT/build-zh" \
  --score-from-lm --pseudo-low 1e-7 \
  --bigram-exclude '藝=店'
```

- `--bigram-exclude 前詞=後詞[,...]`：可重複（等於累加），也可用逗號一次給多對；
  預設空清單（不排除）。空字串視為空清單，所以 `N=0` 且清單空時輸出與不給旗標
  逐位元組相同。
- `--bigram-exclude-file <path>`：一行一對 `前詞=後詞`，空行與 `#` 註解略過；
  可與 `--bigram-exclude` 併用，兩邊都作用在同一份基底 bigram 上。
- 只砍清單裡**真的存在於基底 LM** 的 pair；清單有、LM 沒有的那幾筆不算（不報錯，
  只是不計入砍掉的筆數）。
- 清單與實際砍掉的筆數寫進 `manifest.options.BigramExcluded`（命令列那一段）／
  `BigramExcludedDropped`；檔案清單另外記 `BigramExcludeFileSha256` 與
  `BigramExcludeFilePairs`，不把幾百萬對塞進 manifest。`report.txt` 也有
  `== bigram 明確排除 ==` 一段。
- 與 `--bigram-min-count` 可同時使用：先 min-count 砍、再排除清單，兩者都作用在
  同一份基底 bigram 上。
- 核對點：`--pseudo-low 1e-7 --bigram-exclude '藝=店'` 的 `lm.bin` 是
  `ed41faf9459230c06cf8b244010429e51bb551ee4a85a09aedac3377a712609a`（60,423,865
  位元組，bigram 11,999,999）。

### 3.2 自動偵測低頻假高分 pair

`scripts/lm-noise.py` 把「`藝|店` 這種低頻 pair 造成假詞虛高」變成可重跑的規則。
它只讀基底 LM（`$DATA/lexicon/base/lm.bin`）、BopoMola 的 `bigram.sjlm`（整數
pair 次數）與 `$DATA/lexicon/words.tsv`（已知詞面），**不讀評測題目**：

```sh
python3 scripts/lm-noise.py \
  --lm "$DATA/lexicon/base/lm.bin" \
  --counts "$BOPOMOLA_LM/bigram.sjlm" \
  --lexicon-words "$DATA/lexicon/words.tsv" \
  --out /tmp/lm-noise-exclude.txt \
  --evidence /tmp/lm-noise-evidence.tsv
```

`$BOPOMOLA_LM/bigram.sjlm` 是 BopoMola release `sj-lm-7-9.7m` 的
`data/lm/bigram.sjlm`（SHA-256 見 BopoMola 的 `data/bigram.sjlm.sha256`）；repo
不帶這份檔。

規則（單一常數、對所有 pair 一致）：

1. BopoMola 原始次數 `count(prev,next) < 20`；
2. 基底 LM 的 `p(next|prev) / p_uni(next) > 8`；
3. 前詞在 BopoMola 的總次數 `< 30000`（條件機率的分母太小）；
4. 前詞、後詞各一個字（合成候選是兩字詞，例如 `藝店`）；
5. `prev+next` 不在 `words.tsv`（已知詞不砍，避免傷到真實詞義）；
6. 前詞**不是常見姓氏**（預設讀 `scripts/lm-noise-surnames.txt`；見下）。

第 6 條是 v2 補的。v1（只有 1–5）在 BC13 上產生 62,087 對，其中 2,977 對
（4.8%）的前詞是內政部 112 年前 100 大姓（含異體；如果只用較窄的姓氏清單，
數字會是 2,791 左右，差異來自清單邊界）。這些 pair 裡有很多是「姓＋名用字」：

| 讀音 | 只用 1–5（v1） | 舊 LM（只排 `藝=店`） |
|---|---|---:|
| `ㄌㄧㄠˋ ㄑㄧㄣ` | `廖親`(21318)、`料親`、`廖欽`(22486)，第 3 | `廖欽`(17662)，第 1 |
| `ㄩˊ ㄐㄩㄣˋ` | `於郡`、`於俊`、`余浚`… `余俊` 第 12 | `余俊`(17600)，第 1 |
| `ㄩˊ ㄑㄧㄢˋ` | `瑜倩`、`余謙`… `余倩` 第 25 | `瑜倩`、`余倩`(18412)，第 2 |

所以 v1 清單不能直接取代手工 `藝=店`。v2 用姓氏保護：前詞在清單裡就整個 pair
不排除，姓名維持原本的 bigram。姓氏清單是內政部戶政司「姓氏排名與人數按三階段
年齡分」開放資料 112 年前 100 大姓（政府資料開放授權條款第 1 版；姓氏本身是
事實資料），存在 `scripts/lm-noise-surnames.txt`，檔頭記來源、下載日與異體處理；
它不進資料根，也不改 `manifest.json`。要換成更大的姓氏表（例如 MOI 全量或
`百家姓`）用 `--surname-file`；`--no-surname-protection` 只供對照。

候選 b（只用 `p_uni(後詞)` 當罕用字門檻）量過但不能用：2,977 對姓氏 pair 的
`p_uni` 分佈與非姓氏 pair 幾乎重疊（中位數 2.38e-5 vs 3.58e-5；10% 1.60e-6 vs
3.30e-6；90% 9.37e-5 vs 1.83e-4）。`廖|欽` 的 `p_uni` 是 2.28e-5，位在清單
中位數附近；門檻要低到能保留它，仍會排除 49% 的姓氏 pair（包括 `余倩`，
9.61e-6），而且 `藝|店`（1.16e-4）反而不會被排除。門檻要高到排除 `藝|店`，
又會排除 93% 的姓氏 pair。因此 b 不能同時保住人名與動機案例；c（a＋b）只會
在 a 之上再多砍 pair，沒有量到好處，所以採用 a。

輸出是 `前詞=後詞` 一行一對，可直接給
`--bigram-exclude-file`（或把逗號接起來給 `--bigram-exclude`）。同一份輸入跑兩次
輸出逐位元組相同（走訪順序固定、最後按 pair 的 UTF-8 位元組排序）；
`python3 scripts/test_lm_noise.py` 有合成檔的單元測試（含姓氏保護與 opt-out）。

在 BC13 上，v2 清單是 59,110 對（v1 62,087 減掉 2,977 對姓氏 pair），
SHA-256 `7726f16ab95c624b5503a26d2842204cffb82a58dead3420430452d79e806d44`；
`廖=欽` 不在清單，清單裡前詞是姓氏的 pair 是 0 對。用它重建 shadow LM
（`lm.bin` `2772d5754615a44525c216501dbaf0d8ac87126ab91fe49d06e7b6c028d1efc5`，
60,187,429 位元組；`lexicon.bin` 仍 `5956a7d7…`）跑 1151 題，與只排
`藝=店` 相比：

| 判準 | 只排 `藝|店` | v2 清單 | Δ |
|---|---:|---:|---:|
| top1 | 914（79.4%） | 914（79.4%） | 0 |
| top5 | 1101（95.7%） | 1102（95.8%） | +1 |
| top10 | 1115（96.9%） | 1115（96.9%） | 0 |
| oracle@32 | 1132（98.3%） | 1132（98.3%） | 0 |
| OOV | 19（1.7%） | 19（1.7%） | 0 |
| CER | 333/9590（3.47%） | 332/9590（3.46%） | −1 錯字 |

逐題：top1 變好 0、變壞 0；CER 變好 1 題（`moedict/35`，2→1 錯字）、變壞 0；
正解候選排名變好 6 題、變壞 0（排名只看 `bench --cases` 的 rank）。tune（920）
top5 95.7%→95.8%、CER 3.28%→3.28%（0 題變壞）；holdout（231，舊切分、非盲測）top1 74.0%、
top5 95.7%→95.7%、CER 4.22%→4.17%（0 題變壞）。`ㄌㄧㄠˋ ㄑㄧㄣ` 的
`廖欽` 在舊 LM 與 v2 都是第 1（17662），候選前 5 名逐字相同。v2 清單與證據
留在 `/tmp/opencode/lm-noise-v2/`，**沒有**裝進資料根。

**目前結論：不採用清單。** 工具存在、姓氏保護預設開啟，但 v2 清單量測只
+1 top5、−1 CER、0 題變壞，收益太小；採用還要重建資料包與 rebless（`廖欽`
等 golden），成本大於效益。正式配方仍用 `--bigram-exclude '藝=店'`；要重新
評估時再加 `--bigram-exclude-file <清單>`。限制：前 100 大姓涵蓋 96.6% 人口，
罕姓（例如 `粘`、`佘`）仍可能被規則砍到；要更保守就換更大的姓氏表。

## 4. 從零驗證

1. `0c-compile` 產物兩個 SHA 對上 §1。
2. `zh-lexmerge --pseudo-low 0` 的 `lm.bin` 對上 `8e517a75…`、`lexicon.bin`
   對上 `5956a7d7…`。
3. 上層 `manifest.json` 用 `ht-cli data manifest` 重算後，`ht-cli data verify`
   13/13、0 錯誤。

時間參考（20 核機器）：`0c-compile` 約 31 秒；`zh-lexmerge` 約 25–40 秒；
兩者都是 CPU bound，記憶體高峰約數 GB。
