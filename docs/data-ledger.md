# 注音來源帳本與 tier

每一筆注音詞條都要回答「這筆資料從哪來、能不能信」。來源帳本
（`sources/ledger.tsv`）記錄每個 origin 的上游、pin、授權與層級；編譯後的
詞庫把層級寫進 `flags` 的兩個空位元，讓成本模型之後能 O(1) 讀。

## 分工：哪些進 repo、哪些只在資料根

| 位置 | 內容 | 進 git |
|---|---|---|
| repo `crates/ht-data/src/zh/ledger.rs` | 帳本與 `chars.tsv`／`words.tsv` 的解析、origin 檢查（含測試） | 是 |
| repo `crates/ht-data/src/zh/merge.rs` | tier 規則（`base_tier`、`bopo_entry_tier`） | 是 |
| repo `crates/ht-cli/src/bin/zh-lexmerge.rs` | build 的接線：讀帳本、算 tier、寫 manifest／report | 是 |
| repo `docs/data-ledger.md` | 這份 schema 與規則說明 | 是 |
| 資料根 `lexicon/sources/ledger.tsv` | 帳本內容本身 | 否 |
| 資料根 `lexicon/chars.tsv`、`lexicon/words.tsv` | 基底字／詞來源 | 否 |
| 資料根 `lexicon/base/` | 合并前的基底 pack（0c-compile 產物，pin 在 manifest 的 SHA） | 否 |
| 資料根 `build-zh-tier/`（或 `--out`） | build 產物：`lexicon.bin`、`lm.bin`、`manifest.json`、`report.txt` | 否 |

帳本是**資料**，不是程式：改一個 pin 不需要動 repo；改欄位定義或規則就要動
`ledger.rs`／`merge.rs` 並更新這份文件。

## mcbopomofo 與 phrase.occ

資料根帳本的 `mcbopomofo` 列（`lexicon/sources/ledger.tsv`）把 `phrase.occ`
列在同一 origin：pin `a5ad2e94a173d6721b9d52e60f4d0266251a76ba`、授權 MIT，
與 `docs/lm-rebuild.md` §1.1 及 `legal/licenses/ZH-DATA-NOTICE.txt` 一致。
帳本備註「有 phrase.occ 次數→T1、無頻率→T2」是 tier 規則的來源說明；實際
`zh-lexmerge` 仍是用 `lexicon/base/lm.bin` 的 `uni > 平滑地板` 判 T1，不直接
讀 phrase.occ。phrase.occ 如何變成 base LM 的 `mcbopomofo` 欄，見
`docs/lm-rebuild.md` §1.1。

## 帳本格式

`lexicon/sources/ledger.tsv` 是 UTF-8 TSV，一列一個 origin：

```
origin｜上游 repo／URL｜pin（commit 或版本）｜授權｜tier｜備註
```

- `#` 開頭是註解、空行略過；非註解列必須剛好 6 欄。
- `tier` 欄是該 origin 的**預設**層級文件；逐筆變化由 `merge.rs` 的規則決定
  （同一 origin 的詞可能有不同頻率狀態，見下）。
- BopoMola 的各個 `bopomola-*` 只出現在合并後的詞庫，不在
  `chars.tsv`／`words.tsv`，所以不是 build 檢查的對象；它們的上游與授權以
  註解記在帳本尾端。

build 的硬性檢查（`ledger::check_origins`）：`chars.tsv` 與 `words.tsv` 出現的
**每個** origin 都必須在帳本裡、且 `pin` 非空。缺一個就讓 build 失敗，不是警告。

## tier 的定義

| tier | 意義 |
|---|---|
| T1 | 有可比較的頻率／權重 |
| T2 | 有詞有讀音，但沒有頻率 |
| T3 | 只有字集來源（CNS-only 罕讀、CNS 鏡像） |
| 0 | 未分層（保留值；正常 build 不應出現） |

寫進 `lexicon.bin` 的 `flags`：

| 位元 | 用途 |
|---|---|
| bit 0 | correction（`FLAG_CORRECTION`） |
| bit 1 | rare（`FLAG_RARE`） |
| bit 2–3 | tier：0＝未分層、1＝T1、2＝T2、3＝T3 |

`EntryView.tier` 用一個遮罩＋位移讀出，沒有額外查表、索引或配置；詞庫格式與
大小都沒有增加（bit 2–3 原本是空的）。

## 規則

基底詞條（`chars.tsv`／`words.tsv`，`merge.rs::base_tier`），依序取第一個成立者：

1. origin 含 `curated` → T1。
2. origin 是 CDC／政府名錄（`cc-cedict`、`gov-agencies`、`moe-schools`、
   `nhi-hospitals`、`moi-places`、`moi-villages`）→ T2。
3. origin 只有 `cns11643`，或含 `mcbopomofo-rare` → T3。
4. 在基底 LM 有真實頻率（`uni(surface)` 大於平滑地板）→ T1。
5. 其餘 → T2。

「平滑地板」＝基底 LM 的最小 unigram；沒有頻率的詞共享這個值，所以
`uni > floor` 就是「有真實頻率」的判準。由詞庫規則產生、不在 TSV 的讀音
（變體、聲調衍生）繼承同詞面主讀音（`prw` 最大者）的 tier。

BopoMola 詞條（`merge.rs::bopo_entry_tier`）：分數封頂
（`-7.17149945`／`-7.04116568`／`-6.60980192`，上游沒有真實頻率時的佔位值）
→ T2，否則 → T1。

## 語言模型與 PseudoUnigram

舊行為把所有 BopoMola 新詞面塞 `PseudoUnigram = 1e-6`，看起來像頻率但其實
是佔位值。現在：

- 只有 **T1** 新詞面拿 `1e-6`。
- **T2／T3** 新詞面不進 LM，引擎自然用 `UNSEEN = 1e-8`。
- manifest 記 `PseudoUnigramPolicy`（用途說明與本次筆數）與 `NoUnigramWords`
  （沒有 unigram 的新詞數）。

## manifest 欄位

`zh-lexmerge` 寫的 `manifest.json` 除了 `files`（size／SHA-256）與 `counts`：

| `counts` 欄位 | 內容 |
|---|---|
| `entries` | 合并後詞條數（詞面×讀音） |
| `words` | 詞庫詞面數 |
| `lm_words` | LM 的 unigram 詞面數（T2／T3 不進 LM，所以會小於 `words`） |
| `bigrams` | bigram 數 |

`options` 多了：

| 欄位 | 內容 |
|---|---|
| `TierSource` | tier 規則的字串描述（與 `base_tier`／`bopo_entry_tier` 同一套） |
| `TierCounts` | 各層實際筆數（`unset`／`T1`／`T2`／`T3`） |
| `PseudoUnigramPolicy` | 偽計數只給 T1 的理由與本次筆數 |
| `NoUnigramWords` | 沒有 unigram 的新詞面數（T2／T3） |
| `LedgerSha256` | 帳本內容的 SHA-256（來源可追到哪一份帳本） |
| `MergedFrom`、`ScoreMode`、`DisplaceEpsilon`、`PathClamped` | 合并設定（沿用既有欄位） |

## 可重現性

- 同一份來源、同一個 pin：build 跑兩次，`lexicon.bin`、`lm.bin` 與
  `manifest.json` 逐位元相同。
- 把 repo 與資料根複製到另一個路徑再 build，SHA 不變（輸出檔不含絕對路徑）。
- `report.txt` 列出來源 pin 清單、各 tier 筆數、被丟棄的筆數與理由，以及
  合并／墊高的前 50 筆。
- 基底 pack 的來源與 SHA 記在 `lexicon/base/manifest.json`；帳本的 SHA 記在
  產物 manifest 的 `LedgerSha256`。

## 與成本模型的界線

這一層只把 tier **寫進資料**。依 tier 調整成本（罰則、候選順序）是另一包
`tier-cost` 的事；在它落地前，tier 對按鍵延遲與候選順序沒有任何影響。
