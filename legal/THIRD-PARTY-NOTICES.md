# 第三方授權與聲明

本檔逐來源列出 HachiType 使用的第三方資料、模型與題庫。散布時保留本檔與
[`licenses/`](licenses/) 的完整條款。來源方未背書本專案，也未參與本專案的模型訓練或輸出。

Rust crate 的授權另外列在 [`RUST-THIRD-PARTY-NOTICES.md`](RUST-THIRD-PARTY-NOTICES.md)，
由 `scripts/gen-rust-notices.py` 從 `Cargo.lock` 產生：DLL 與執行檔靜態連結了 600 多個
crate，那些不是資料，所以不混進這份由人工維護的清單。

## 獨立實作聲明

本專案（HachiType）為獨立實作。除本檔與 [`licenses/`](licenses/) 明確標示的資料檔、模型與
第三方檔案，起始自前身專案 0c-ime 的程式移植（同一著作權人，AGPL-3.0；該部分之後
經過多輪重寫，現況可能與上游大幅不同），以及 `scripts/eval/stats.py`（衍生自 BopoMola
`tools/evalstats.py`，Apache-2.0，見第 20 節 L-35；已修改）之外，其餘程式碼皆由本專案
自行撰寫。

文件中引用的專案名稱、行為描述與規格，僅作為介面與行為的參考；對應的商標與著作權屬
各專案所有者。本專案與各來源方沒有隸屬、贊助或背書關係，來源方也未參與本專案的模型
訓練或輸出。

若發現任何未標註的來源，請開 issue 指正。

HachiType is an independent implementation. Except for the data files, models, third-party files
explicitly identified in this file and [`licenses/`](licenses/), code originally ported from
the predecessor project 0c-ime (same copyright holder, AGPL-3.0; since rewritten in multiple
rounds, the current state may differ substantially from upstream), and `scripts/eval/stats.py`
(derived from BopoMola's `tools/evalstats.py`, Apache-2.0, see section 20 / L-35; modified),
all other code was written by this project. Project names and behavior descriptions cited
in the documentation are references for interface and behavior compatibility only; all
trademarks and copyrights remain with their respective owners. HachiType has no affiliation
with, sponsorship by, or endorsement from any source project, and no source project participated
in this project's model training or output. Open an issue if you find an unattributed source.

## 1. 本專案（L-00）

- 授權：AGPL-3.0-only。
- 著作權：Funmula Co., Limited 與 0C contributors。
- 全文：[`../LICENSE`](../LICENSE)。

## 2. Mozc OSS `dictionary_oss`（L-01）

- 來源：<https://github.com/google/mozc>，tag `3.35.6354`，commit `0136c35782536cb43d710575c311cd4185982738`。
- 使用：`ja-lexicon-mozc-v2.pack`。
- 授權：BSD-3-Clause AND NAIST-IPAdic AND ICOT-Free-Software；沖繩辭書 Public Domain。
- 著作權與聲明：
  - Copyright 2010-2018, Google Inc. All rights reserved.
  - Copyright 2000, 2001, 2002, 2003 Nara Institute of Science and Technology. All Rights Reserved.
  - ICOT Free Software 的 `NO WARRANTY` 與散布條件。
  - 沖繩辭書為 Public Domain。
- 全文與上游說明：[`licenses/Mozc-LICENSE.txt`](licenses/Mozc-LICENSE.txt)、
  [`licenses/Mozc-README.txt`](licenses/Mozc-README.txt)。

Mozc 資料不可整體改標成單一 BSD-3-Clause；上述每一段聲明都要保留。

## 3. 現代書き言葉UniDic 2025.12（L-02）

- 來源：`unidic-cwj-202512`，<https://clrd.ninjal.ac.jp/unidic/>。
- 使用：`ja-lexicon-public-core.pack`。
- 授權：GPL-2.0-only OR LGPL-2.1-only OR BSD-3-Clause；本專案選 BSD-3-Clause。
- 著作權：Copyright (c) 2023 National Institute for Japanese Language and Linguistics；
  網站版另記 `Copyright (c) 2011-2021, The UniDic Consortium`。
- 著作者表示：The UniDic Consortium／National Institute for Japanese Language and
  Linguistics；現代書き言葉UniDic 2025.12；實作：小木曽智信。
- 全文與著作者：
  [`licenses/UNIDIC-BSD-2025.12-artifact.txt`](licenses/UNIDIC-BSD-2025.12-artifact.txt)、
  [`licenses/UNIDIC-BSD-consortium.txt`](licenses/UNIDIC-BSD-consortium.txt)、
  [`licenses/UNIDIC-AUTHORS.md`](licenses/UNIDIC-AUTHORS.md)、
  [`licenses/UNIDIC-COPYING.txt`](licenses/UNIDIC-COPYING.txt)。

兩份 BSD 的著作權行不同，散布時兩份都附，不合併成單一著作權人。

## 4. MeCab IPADic 2.7.0（L-03）

- 來源：`mecab-ipadic-2.7.0-20070801`。
- 使用：`ja-lexicon-public-core.pack` 的 fallback 詞條。
- 授權：NAIST-IPAdic ＋ ICOT Free Software。
- 著作權：Copyright 2000, 2001, 2002, 2003 Nara Institute of Science and Technology.
- 全文：[`licenses/IPADIC-COPYING.txt`](licenses/IPADIC-COPYING.txt)。NAIST 聲明與 ICOT
  `NO WARRANTY` 不得刪除。

## 5. 0C 自有詞條與詞頻（L-04、L-05、L-19）

- 來源：`curated`、`0c_collect`。
- 使用：`ja-lexicon-public-core.pack` 的 curated 詞條、注音詞典與語言模型。
- 授權：
  - 產品注音詞典與語言模型的 `curated`、`0c_collect` 系列：CC-BY-SA-4.0。
  - public-core 詞典的 `lex-curated-0c`：CC-BY-4.0（manifest 標為 project-owned,
    outbound CC-BY-4.0）。
- 署名：Funmula Co., Limited；<https://0c.biggo.com>。
- 全文與逐來源聲明：[`licenses/ZH-DATA-NOTICE.txt`](licenses/ZH-DATA-NOTICE.txt)、
  [`licenses/CC-BY-SA-4.0.txt`](licenses/CC-BY-SA-4.0.txt)、
  [`licenses/CC-BY-4.0.txt`](licenses/CC-BY-4.0.txt)。

## 6. libchewing-data `chewing_v4`（L-06）

- 來源：<https://codeberg.org/chewing/libchewing-data>，commit `e5d726d9c09afd562309b05d9adad29940de5ebb`。
- 使用：`build-zh-bigram/lm.bin` 的注音 bigram。
- 授權：CC-BY-4.0。
- 署名：libchewing-data（新酷音詞庫）`dict/chewing_v4`，libchewing Core Team。
- 全文：[`licenses/CC-BY-4.0.txt`](licenses/CC-BY-4.0.txt)；逐來源聲明見
  [`licenses/ZH-DATA-NOTICE.txt`](licenses/ZH-DATA-NOTICE.txt)。

## 7. OpenCC（L-07）

- 來源：<https://github.com/BYVoid/OpenCC>，ver.1.4.2，commit `025f371dc76b598d77384fbdab90c937471844d8`。
- 使用：`CJK_Compatibility_Ideographs.txt`、`TSCharacters.txt`、`TSPhrases.txt`、
  `TWVariants.txt`、`TWVariantsRevPhrases.txt`。
- 授權：Apache-2.0。
- 署名：Copyright 2010-2026 Carbo Kuo and contributors。
- 全文：[`licenses/Apache-2.0.txt`](licenses/Apache-2.0.txt)。

## 8. English Speller Database／SCOWL（L-08）

- 來源：<https://github.com/en-wl/wordlist/tree/7e99edab8e32f9f9ea2b15f249ca8d4d67237410>，
  2026.02.25；ESDB 匯出 SHA-256 `770dd3e42d20b47bb2dd87d150db4ee5472841a7f062876592f67840f5a0b902`。
- 使用：`english/words.bin`。
- 授權：SCOWLv2 permission（MIT-like）。
- 著作權：Copyright 2000-2026 by Kevin Atkinson；特別感謝 Alan Beale（12dicts／ENABLE2K）。
- 全文：[`licenses/ESDB-SCOWL-LICENSE.txt`](licenses/ESDB-SCOWL-LICENSE.txt)；建置與
  選用規則見 [`licenses/ENGLISH-DATA-NOTICE.txt`](licenses/ENGLISH-DATA-NOTICE.txt)。

SCOWL 部分資料來自 COCA 的 3-gram；該使用受採購時的 NDA 約束。散布時保留上游
LICENSE 全文，不移除 COCA 段落。

## 9. 日文共用分詞器（L-09）

- 來源：`jeffpeng3/0c-ja-reranker`，rev `7450e10fe8b673560044c5db08ad3006a06d7a6e`；
  <https://huggingface.co/jeffpeng3/0c-ja-reranker/tree/7450e10fe8b673560044c5db08ad3006a06d7a6e>。
- 使用：`models/ja-tokenizer/public_core_ja.model`（與已移除的日文 reranker、標點模型
  共用的 SentencePiece 分詞器）。
- 授權：CC-BY-SA-4.0。
- 訓練資料：CC BY-SA 日文 experimental 語料（Wikipedia 與 Stack Exchange）。
  修改：正規化、去重、抽樣、斷詞、tokenization，模型由 0C 從零訓練。
- 署名：Wikipedia contributors；Stack Exchange Network 與各投稿作者、原問題 URL。
  來源方未背書本專案。
- 全文：[`licenses/CC-BY-SA-4.0.txt`](licenses/CC-BY-SA-4.0.txt)。

reranker 權重（`models/reranker-extra/`）已於 2026-12-11 整條移除，搬離資料根目錄；
分詞器本身仍隨資料目錄留存、不進 manifest 的隨附清單。若未來重新納入 reranker 散布，
必須附本節與 CC BY-SA 4.0 全文。

## 10. 日文標點（L-10）

- 來源：`jeffpeng3/0c-ja-punct`，rev `ff9166abc620b6716ac7de73cfa67335e6b985d2`；
  <https://huggingface.co/jeffpeng3/0c-ja-punct/tree/ff9166abc620b6716ac7de73cfa67335e6b985d2>。
- 使用：`models/punctuation-public-core/model.int8.onnx`、`vocab.json`，以及共用的
  `models/ja-tokenizer/public_core_ja.model`。
- 授權：MIT。
- 附帶聲明：模型卡含 UniDic 與 IPADic 的來源聲明；相關全文見第 3、4 節。
- 狀態：2026-11-20 起不再使用，程式不載入，權重留在資料目錄供回溯；不隨安裝包散布。
- 全文：[`licenses/MIT.txt`](licenses/MIT.txt)。

## 11. 注音模型：第三方 Funmula（L-11、L-12）

這兩個模型是第三方（Funmula）提供的 MIT 模型。`MIT-Funmula.txt` 明確允許
distribute，條件是保留 copyright 與授權全文；本專案已遵守，因此 `zh-select`
**隨 MSI 散布本地轉出的 Q8_0 GGUF**（L-11）。`zh-punct` 已移除，仍不散布（L-12）。

| 角色 | repo | rev | 來源 |
|---|---|---|---|
| `zh-select` | `Funmula/0c-sequence-d512` | `3533e34ef25896afeacc928d136ba7f35783bba7`（`3533e34e`） | <https://huggingface.co/Funmula/0c-sequence-d512/tree/3533e34ef25896afeacc928d136ba7f35783bba7> |
| `zh-punct` | `Funmula/0c-punct-d512` | `105c2770e0b7cf4ce44a792b3b186000dd1727d9`（`105c2770`） | <https://huggingface.co/Funmula/0c-punct-d512/tree/105c2770e0b7cf4ce44a792b3b186000dd1727d9> |

`zh-punct` 自 2026-11-20 起不再被程式載入，2026-11-21 從 catalog 移除；檔案仍標「不轉散布」。

- 授權：MIT；Copyright (c) 2026 Funmula Corp Limited。
- 全文：[`licenses/MIT-Funmula.txt`](licenses/MIT-Funmula.txt)，已隨 MSI 安裝到 `legal\licenses\`。
- 散布檢查（L-11）：`model.q8_0.gguf`、`vocab.json`、`models/manifest.json` 與
  `models/zh-select/manifest.json` 隨 MSI 散布，四筆都是 catalog 的 `shipped: true`；
  `model.onnx` 只是本機轉檔來源，不進 MSI、Release 或 git。
- 散布檢查（L-12）：`models/zh-punct/` 全部檔案不進 MSI、Release 或 git。

## 12. 注音詞典其他來源（L-13～L-17、L-28）

`build-zh` 的 14 個來源與完整聲明在
[`licenses/ZH-DATA-NOTICE.txt`](licenses/ZH-DATA-NOTICE.txt)。摘要：

| 來源 | 授權 | 署名 |
|---|---|---|
| 小麥注音（McBopomofo） | MIT | Copyright (c) 2011-2026 Mengjuei Hsieh et al.；BPMFMappings 最初簡化自 libtabe `tsi.src`（BSD） |
| 全字庫 CNS11643 | 政府資料開放授權條款第 1 版 | 全字庫（CNS11643 中文標準交換碼全字庫） |
| CC-CEDICT | CC-BY-SA-4.0 | CC-CEDICT，MDBG 與 CC-CEDICT 編者 |
| 中文維基百科 n-gram | CC-BY-SA-4.0 | Wikipedia contributors |
| 內政部、教育部統計處、健保署、檔案管理局 | 政府資料開放授權條款第 1 版 | 各資料集提供機關 |
| BopoMola 合併詞庫層（上游 `Nanako0129/BopoMola`，B+） | 逐檔：CC-BY-SA-4.0、MIT、BSD-3-Clause、政府資料開放授權條款第 1 版、CC0 | 小麥注音、libtabe、Wikipedia／Wiktionary 貢獻者、CC-CEDICT 貢獻者、name-suggestion-index contributors、國家教育研究院、30 個政府開放資料提供機關 |

B+ 的新詞不照抄 BopoMola 分數：以自家 LM unigram 計分，並用墊高規則避免新詞
擠掉既有第一名；`萌典補詞` 等 CC BY-ND 內容排除。逐檔授權、修改標示、政府資料
提供機關清單與 NSI BSD-3-Clause 全文見 `ZH-DATA-NOTICE.txt` 的 bopomola 一節；
法務結論待法務確認。

政府資料開放授權條款第 1 版允許重製、改作、散布與商業利用，要求署名；條款全文與
各資料集出處見 `ZH-DATA-NOTICE.txt`。

## 13. 評測題庫（L-18，不散布）

`ht-testdata` 只用於內部評測，不隨產品散布。若未來要散布，必須逐檔補上：

- `ja/modern_500.json`、`ja/hard_cases.json`：CC0-1.0。
- `ja/anthy_corpus1.json`：Public Domain（Anthy `calctrans/corpus.1.txt`）。
- `ja/ajimee_200.json`：CC-BY-SA-3.0；程式 CC0-1.0。全文見
  [`licenses/CC-BY-SA-3.0.txt`](licenses/CC-BY-SA-3.0.txt) 與
  `ht-testdata/ja/LICENSE-ajimee.txt`。
- `golden`、`eval`、`fuzzy`：0c 自製或由上述題庫衍生；來源與授權見各目錄 README。

## 14. GPUI Kit 與 GPUI（L-26、L-27）

- 來源：
  - GPUI Kit：<https://github.com/longbridge/gpui-kit>，crates.io `gpui-kit` 0.10.0、
    `gpui-base` 0.10.0、`gpui-component` 0.10.0、`gpui-kit-assets` 0.10.0、
    `gpui-component-macros` 0.10.0。
  - GPUI：<https://github.com/zed-industries/zed>，crates.io `gpui-pre` 0.3.12；GPUI Kit
    以 `gpui` 名稱引入，另含 `gpui-pre-*` 系列。
- 使用：`crates/ht-settings-ui/` 的視窗、繪圖與 UI 元件，連進設定程式執行檔散布。
- 授權：Apache-2.0。
- 著作權：
  - Copyright 2024 - 2026 Longbridge <https://longbridge.com>（GPUI Kit 各 crate 的
    `LICENSE-APACHE`）。
  - Copyright 2022 - 2025 Zed Industries, Inc.（`gpui-pre` 的 `LICENSE-APACHE`）。
- 上游 crate 沒有額外的 `NOTICE` 檔；散布時保留上述著作權行與 Apache-2.0 全文，
  不得移除或改寫。
- 全文：[`licenses/Apache-2.0.txt`](licenses/Apache-2.0.txt)。

## 15. 日文神經轉換 Jinen v2 small（L-21）

- 來源：訓練在 `jeffpeng3/0c-training`；權重發佈於
  <https://huggingface.co/togatogah/jinen-v2-small.gguf>，rev
  `3461d0573ab447985badde3174165b967d06076c`。
- 使用：`models/external/jinen-v2-small/jinen-v2-small-Q4_K_M.gguf`，日文轉換的預設神經
  後端；tokenizer 沿用 `models/quant/jinen-v2-xsmall/tokenizer.json`。
- 量化：Q4_K_M 由上游在同一個 HF revision 發佈（`jinen-v2-small-Q4_K_M.gguf`，
  72,123,008 bytes，SHA-256
  `26a6a71020a8d12908615d6ed2541ad6d6d9b73fc179d8d5472eb1c709bb1300`），
  本專案沒有自行重新量化。
- 授權：CC-BY-SA-4.0（上游模型卡與 `manifest.json` 都標這個授權）。
- 訓練資料與署名：
  - 訓練語料部分使用國立國會圖書館「全国書誌データ」（2026-07-09 取得）與國立國會
    圖書館サーチ的書誌資料，經加工後使用。
  - 加工與模型製作：Hitoshi Togasaki。國立國會圖書館未製作、提供或保證本模型。
  - 其餘訓練語料組成上游未完整公開，模型卡只列上述書誌資料。
- 散布條件：附本節與 CC-BY-SA-4.0 全文；標明模型名稱、作者與來源 revision。量化、
  轉檔或微調會產生 Adapted Material，散布時必須同採 CC-BY-SA-4.0，不能改標成
  AGPL-3.0-only。模型權重與本專案程式分開授權。
- 全文：[`licenses/CC-BY-SA-4.0.txt`](licenses/CC-BY-SA-4.0.txt)。

## 16. 完整條款索引

| 檔案 | 用途 |
|---|---|
| [`licenses/Mozc-LICENSE.txt`](licenses/Mozc-LICENSE.txt) | Mozc BSD-3-Clause、NAIST／IPAdic、ICOT、沖繩辭書 |
| [`licenses/Mozc-README.txt`](licenses/Mozc-README.txt) | Mozc 上游來源與 IPAdic 說明 |
| [`licenses/UNIDIC-BSD-2025.12-artifact.txt`](licenses/UNIDIC-BSD-2025.12-artifact.txt) | UniDic artifact 版 BSD |
| [`licenses/UNIDIC-BSD-consortium.txt`](licenses/UNIDIC-BSD-consortium.txt) | UniDic 網站版 BSD |
| [`licenses/UNIDIC-AUTHORS.md`](licenses/UNIDIC-AUTHORS.md) | UniDic 著作者表示 |
| [`licenses/UNIDIC-COPYING.txt`](licenses/UNIDIC-COPYING.txt) | UniDic 三重授權聲明 |
| [`licenses/IPADIC-COPYING.txt`](licenses/IPADIC-COPYING.txt) | IPADic NAIST／ICOT |
| [`licenses/CC-BY-4.0.txt`](licenses/CC-BY-4.0.txt) | CC-BY-4.0 全文 |
| [`licenses/CC-BY-SA-4.0.txt`](licenses/CC-BY-SA-4.0.txt) | CC-BY-SA-4.0 全文 |
| [`licenses/CC-BY-SA-3.0.txt`](licenses/CC-BY-SA-3.0.txt) | CC-BY-SA-3.0 全文（題庫用） |
| [`licenses/Apache-2.0.txt`](licenses/Apache-2.0.txt) | OpenCC、GPUI Kit、GPUI、BopoMola（L-35）的 Apache-2.0 全文 |
| [`licenses/MIT.txt`](licenses/MIT.txt) | 日文標點 MIT 全文 |
| [`licenses/MIT-Funmula.txt`](licenses/MIT-Funmula.txt) | Funmula 注音模型 MIT 全文 |
| [`licenses/ESDB-SCOWL-LICENSE.txt`](licenses/ESDB-SCOWL-LICENSE.txt) | ESDB／SCOWL 全文 |
| [`licenses/ZH-DATA-NOTICE.txt`](licenses/ZH-DATA-NOTICE.txt) | 注音詞典 14 個來源的版本、署名與授權 |
| [`licenses/name-suggestion-index-BSD-3-Clause.txt`](licenses/name-suggestion-index-BSD-3-Clause.txt) | BopoMola 名單層所用 NSI 的 BSD-3-Clause 全文 |
| [`licenses/ENGLISH-DATA-NOTICE.txt`](licenses/ENGLISH-DATA-NOTICE.txt) | 英文詞表的建置與來源聲明 |

## 17. 第三方使用方式總表

這張表是「用了就要寫」的反查表：repo 內每個第三方痕跡都要能在這裡找到對應列。
除第 20 節列出的衍生程式（`scripts/eval/stats.py`）外，本專案的程式碼沒有貼上上游
原始碼；行為與演算法是介面相容的參考。
程式碼來源有兩個：一是前身 0c-ime（同一著作權人，AGPL-3.0）：`ht-tsf` 的多個模組
**起始自** 0c `platforms/windows/tsf` 的移植（逐檔清單見下表），之後經過多輪重寫，
現況可能與上游大幅不同；二是 BopoMola `tools/evalstats.py` 的衍生程式
`scripts/eval/stats.py`（Apache-2.0，見 L-35）。下表的移植清單只標示**起始來源**，
不代表現況與上游相同；比較時以上游當時的 commit 為準（0c-ime 為 `main 8f443af`，
BopoMola 為 `b310201`）。

| 來源（帳本 ID） | 使用方式 | 具體部分（檔案／行為／演算法） | 授權 | 位置（repo／資料根） |
|---|---|---|---|---|
| 前身 0c-ime（L-00，同一著作權人） | 程式碼移植＋資料 | `crates/ht-tsf/` 的 `service.rs`、`candidate.rs`、`edit.rs`、`uielement.rs`、`keys.rs`、`session.rs`、`ipc.rs`、`privacy.rs`、`cuas.rs`、`langbar.rs`、`dll.rs`（已移到 `crates/ht-tsf-dll/src/lib.rs`）等**起始自** 0c `platforms/windows/tsf` 的移植，之後大幅改寫，現況可能與上游不同；`ht-core` 多個模組標「對照前身」；`testdata/golden/` 由 0c 帶入 | AGPL-3.0-only（與本專案相同） | 本表列出的 `crates/ht-tsf/` 模組（只標示起始來源，不代表現況與上游相同）；repo `testdata/golden/` |
| Mozc OSS `dictionary_oss`（L-01） | 資料＋行為 | `dictionary00.txt`～`dictionary09.txt` 共 1,289,076 列、`id.def`（81 POS、46 活用型、30 活用形）、`connection_single_column.txt`；去重後 1,220,427 詞條、983,412 詞面、2,672 context。行為：詞成本／連接成本尺度、context ID 矩陣語意、Viterbi 與文節合併 | BSD-3-Clause AND NAIST-IPAdic AND ICOT-Free-Software；沖繩辭書 Public Domain | 資料根 `packs/ja-lexicon-mozc-v2.pack`；`crates/ht-jadic/`；`crates/ht-core/src/ja/decode.rs`、`ja/lexicon.rs` |
| 現代書き言葉UniDic 2025.12（L-02） | 資料 | public-core pack 的詞條與活用（備援，不在 manifest） | BSD-3-Clause（本專案選用） | 資料根 `packs/ja-lexicon-public-core.pack` |
| MeCab IPADic 2.7.0（L-03） | 資料 | public-core pack 的 fallback 詞條 | NAIST-IPAdic ＋ ICOT Free Software | 同上 |
| 0C curated／0c_collect（L-04、L-05、L-19） | 資料 | 自家人工詞條；unigram 詞頻（197 萬篇、7.4 億詞次）；public-core 的 6 筆 curated 詞條 | CC-BY-SA-4.0；public-core 為 CC-BY-4.0 | 資料根 `build-zh/`、`build-zh-bigram/` |
| libchewing-data `chewing_v4`（L-06） | 資料＋行為 | `tsi_unigram.arpa`、`bigram_p50.arpa` → 7,028,326 筆 bigram；符號選單分類參考 `symbols.dat`（未複製序列） | CC-BY-4.0（資料）；libchewing 程式 LGPL-2.1-or-later（僅行為參考） | 資料根 `build-zh-bigram/lm.bin`；`crates/ht-core/src/symbols.rs` |
| OpenCC 1.4.2（L-07） | 資料＋行為 | repo 內 5 個字典共 8,799 行（`TSCharacters` 5,062、`TSPhrases` 484、`TWVariantsRevPhrases` 1,154、`TWVariants` 55、`CJK_Compatibility_Ideographs` 2,044，含註解）；`tw2s` 的正規化、分段、兩組字典最長匹配流程 | Apache-2.0 | `crates/ht-core/data/opencc/`（repo 內副本，與資料根同雜湊）、`crates/ht-core/src/zhconv.rs` |
| ESDB／SCOWL（L-08） | 資料 | `words.bin` 82,015 詞；排序用 ESDB size prior 加自家產品詞先驗，不是語料詞頻 | SCOWL permission（MIT-like） | 資料根 `english/words.bin`；`crates/ht-englishpack/` |
| 0c-ja-reranker（L-09） | 資料（不散布） | 共用 tokenizer（reranker 權重 2026-12-11 移除） | CC-BY-SA-4.0 | 資料根 `models/ja-tokenizer/` |
| 0c-ja-punct（L-10） | 資料（不散布） | 標點模型權重與共用 tokenizer（2026-11-20 起不再載入） | MIT | 資料根 `models/punctuation-public-core/` |
| Funmula `0c-sequence-d512`（L-11） | 資料 | `model.q8_0.gguf` 35,515,136 bytes、`vocab.json` 312,708 bytes、兩份 manifest | MIT | 資料根 `models/zh-select/`（隨 MSI 散布） |
| Funmula `0c-punct-d512`（L-12） | 資料（不散布） | `model.onnx` 130,584,075 bytes、`vocab.json` | MIT | 資料根 `models/zh-punct/` |
| 小麥注音 McBopomofo（L-13） | 資料＋行為 | `BPMFBase.txt` 26,535 列、`BPMFMappings.txt` 145,603 列、`phrase.occ` 161,806 列、破音字優先表 611 列；行為：兩字以上才加詞、聲調選填、候選翻頁、全形標點、大千鍵位 | MIT | 資料根 `build-zh/`、`build-zh-bigram/`；`crates/ht-core/src/session/misc.rs`、`session/input_style.rs`、`zh/keyboard.rs` |
| libtabe | 資料（間接） | `tsi.src` 詞庫，只經 McBopomofo 的 `BPMFMappings` 進來，沒有獨立檔案 | BSD | 同 McBopomofo；無獨立路徑 |
| 全字庫 CNS11643（L-14） | 資料 | 注音屬性與 CNS→Unicode 對照 | 政府資料開放授權條款第 1 版 | 資料根 `build-zh/` |
| CC-CEDICT（L-15） | 資料 | 詞條與拼音（轉注音），未取釋義 | CC-BY-SA-4.0 | 資料根 `build-zh/` |
| 中文維基百科 n-gram（L-16） | 資料 | 文字衍生的詞頻與詞對統計，當 LM fallback | CC-BY-SA-4.0 | 資料根 `build-zh/lm.bin`、`build-zh-bigram/lm.bin` |
| 政府開放資料（L-17） | 資料 | 內政部路名／村里、教育部學校、健保署醫院、檔案管理局機關名錄 | 政府資料開放授權條款第 1 版 | 資料根 `build-zh/` |
| `ht-testdata`（L-18） | 資料（不散布） | `modern_500`、`hard_cases`（CC0）；`anthy_corpus1`（Anthy Unicode `calctrans/corpus.1.txt`，Public Domain）；`ajimee_200`（azooKey AJIMEE-Bench，CC-BY-SA-3.0）；golden／eval／fuzzy | CC0-1.0、Public Domain、CC-BY-SA-3.0 | 資料根 `ht-testdata/`；repo `testdata/golden/`（由 0c-ime 帶入） |
| zenz v2 xsmall（L-20）、zenz v3.2 small／xsmall（L-22、L-23）、duet（L-24） | 資料（不散布） | 各自的 GGUF／ExecuTorch spike 權重 | CC-BY-SA-4.0 | 資料根 `models/external/` 各目錄 |
| Shizuku judge 權重（L-25） | 資料（不散布） | `rinna/japanese-gpt2-xsmall` 的本地 q8_0 轉檔 | MIT；產生程式 GPL-3.0-or-later | 資料根 `models/external/shizuku-judge/` |
| Jinen v2 small（L-21） | 資料 | `jinen-v2-small-Q4_K_M.gguf` 72,123,008 bytes、`tokenizer.json` 2,047,498 bytes | CC-BY-SA-4.0 | 資料根 `models/external/jinen-v2-small/`、`models/quant/jinen-v2-xsmall/` |
| GPUI Kit（L-26） | 程式碼（依賴） | `gpui-kit`、`gpui-base`、`gpui-component`、`gpui-kit-assets`、`gpui-component-macros` 皆 0.10.0 | Apache-2.0 | `crates/ht-settings-ui/Cargo.toml` |
| GPUI（L-27） | 程式碼（依賴） | `gpui-pre` 0.3.12（以 crate 名 `gpui` 引入，含 `gpui-pre-*`） | Apache-2.0 | 同上 |
| BopoMola 合併詞庫層（L-28） | 資料＋行為 | 上游 `mcbpmf-data.txt`（175,802 列）的小麥基底差分、`sandhi-add.tsv` 3,021 列、`names-add.tsv` 8,554 列、`acg-add.tsv` 45,016 列、`it-add.tsv` 1,021 列、`beauty-add.tsv` 539 列；排除 `萌典補詞` 19,607 列（BY-ND）。合併結果：既有 271,170 詞條、輸入 595,231 列、合併後 650,649 詞條、新詞面 370,643、補讀音 1,811、丟棄 2,185；B+ 不照抄上游分數，改用自家 LM unigram 計分（墊高 356,812 條候選路徑）。行為：4 欄 TSV 格式轉換。另含 name-suggestion-index（BSD-3-Clause）與 Wikipedia／Wiktionary 貢獻者的資料；`colloq` 讀音依教育部《重編國語辭典修訂本》決定，辭典內容不散布（CC BY-ND） | 逐檔 CC-BY-SA-4.0／MIT／BSD-3-Clause／OGDL v1／CC0 | 資料根 `build-zh/`、`build-zh-bigram/`；`crates/ht-cli/src/bin/zh-lexmerge.rs`、`crates/ht-data/src/zh/merge.rs` |
| BopoMola 評測 fixture（L-34） | 資料 | `eval/` 子集 9 檔、845 行，逐字複製，與上游 SHA-256 相同 | CC0 | `testdata/eval/bopomola/` |
| BopoMola `tools/evalstats.py`（L-35） | 程式碼（衍生，已修改） | `scripts/eval/stats.py`：compare／mde、精確 McNemar、配對 bootstrap、Garwood 上界、叢集重抽；改名、`mde` 拆分、`main` 改成 ValueError 錯誤路徑、docstring 與註解中文化 | Apache-2.0 | `scripts/eval/stats.py` |
| Mozkey（L-29） | 行為／想法 | rollback window 5 秒、跳過 3 次後降權 40、feedback 最短自動套用 7 字元、神經輸出的 6 條驗證（空輸出、無變化、`reading_len * 3 + 8` 長度、echo 重疊 4 字元、絵文字序列、截斷）、180 ms／60 ms 預算 | BSD-3-Clause | `crates/ht-core/src/personal/`、`session/neural.rs`、`crates/ht-cli/src/bin/jinen-gate.rs` |
| vChewing／唯音（前身威注音）（L-30） | 行為／想法 | 符號選單的分頁概念；組字中加詞至少兩個字（與小麥注音相同的規則） | MulanPSL-2.0；核心引擎 LGPL-3.0 | `crates/ht-core/src/symbols.rs`、`session/misc.rs` |
| RIME `rime-prelude`（L-31） | 行為／資料順序（待確認） | `symbols.yaml` 的分類與順序；注音分頁 42 個中 37 個出自 `/zy`、5 個聲調出自 `/sd`；編號分頁 62 個分散在 `/szq`、`/szh`、`/hzh`、`/lmd`、`/lm` 五類，不是照抄單一分類（數法見第 19 節） | LGPL-3.0 | `crates/ht-core/src/symbols.rs` |
| CPython 3.12 `big5` codec（L-32） | 資料 | `big5.bin` 13,710 筆映射；其中 7 個碼位（`0xA15A`、`0xA1C3`、`0xA1C5`、`0xA1FE`、`0xA240`、`0xA2CC`、`0xA2CE`）沿用 CP950 | PSF-2.0（全文已附 `licenses/PSF-2.0.txt`，待法務確認是否足夠） | `crates/ht-core/data/big5/big5.bin`、`crates/ht-core/src/big5.rs`、`scripts/gen-big5-table.py` |
| Inno Setup 繁中翻譯檔（L-33） | 建置資源 | `ChineseTraditional.isl` 的介面字串（GoneTone，6.5.0+） | Inno Setup license（待確認） | `installer/languages/ChineseTraditional.isl` |
| Microsoft 注音 | 行為 | 反引號前導、`` `u ``／`` `b `` 碼位查詢、`Ctrl+` 標點；只做行為相容，未取用程式碼或資料 | 無開源授權（行為不受著作權保護的部分） | `crates/ht-core/src/engine/prefix.rs`、`session/input_style.rs` |
| Rust crates | 程式碼（依賴） | `Cargo.lock` 的 600 多個散布 crate | 逐 crate 見 `RUST-THIRD-PARTY-NOTICES.md` | `Cargo.lock` |

## 18. 僅行為參考、未隨附的專案

以下專案沒有程式碼或資料隨本專案散布，只在行為與介面設計上當參考；列出來是為了讓
「為什麼這樣做」可追溯，不代表任何授權關係。

- **Mozkey**（<https://github.com/koyasi777/mozkey>，BSD-3-Clause）：日文學習與神經轉換的採用條件。
  引用點：`crates/ht-core/src/session/neural.rs`（驗證順序、預算）、
  `crates/ht-core/src/personal/mod.rs`、`crates/ht-core/src/session/core.rs`
  （rollback window、弱負向訊號、最短自動套用長度）、
  `crates/ht-cli/src/bin/jinen-gate.rs`（三條輸出檢查）。
- **vChewing／唯音**（<https://github.com/vChewing/vChewing-macOS>，前身「威注音」，MulanPSL-2.0；核心模組 LGPL-3.0）：
  `crates/ht-core/src/symbols.rs` 的符號分頁概念、`crates/ht-core/src/session/misc.rs`
  的「加詞至少兩個字」。
- **RIME `rime-prelude`**（<https://github.com/rime/rime-prelude>，LGPL-3.0）：`symbols.yaml` 的分類與符號順序；是否照抄
  待確認，見第 19 節。
- **Microsoft 注音**：前導字元與 `Ctrl+` 標點的行為相容；沒有可散布的原始碼。

## 19. 稽核待確認（未申報或授權未定）

以下是 2026-12-08 法務稽核掃到的落差。本節只記錄事實與待辦，不做法律判斷。

1. **CPython `big5` codec（L-32，已申報但仍待確認）**：<https://github.com/python/cpython/tree/3.12/Modules/cjkcodecs>。
   `crates/ht-core/data/big5/big5.bin` 是從 CPython 3.12 `big5` codec 產生的查表，`include_bytes!` 編進 `ht-core`，屬散布
   內容。PSF-2.0 全文已放進 `licenses/PSF-2.0.txt`（取自本機 CPython 3.12
   `LICENSE.txt`）並隨安裝包散布；這樣是否滿足條件、或需改用
   Unicode 官方 `BIG5.TXT` 重做，待法務與資料來源確認（見 legal/README
   待確認表）。7 個 CP950 特例另外涉及微軟的對照資料，來源與授權待確認。
2. **RIME `symbols.yaml`（L-31）**：`crates/ht-core/src/symbols.rs` 的
   `name: "注音"` 分頁共 42 個符號，其中 37 個（ㄅ～ㄦ）與上游 `punctuator/symbols`
   段的 `/zy` 清單相同，另 5 個聲調符號（ˉˊˇˋ˙）與 `/sd` 相同；整段 42 個只有在把
   `/zy` 與 `/sd` 兩段接起來時才連續，不是 RIME 的單一分類。`name: "編號"` 分頁共
   62 個符號，全部可在上游找到，但分散在 `/szq` 20 個（①～⑳）、`/szh`
   10 個（⑴～⑽）、`/hzh` 10 個（㈠～㈩）、`/lmd` 12 個（Ⅰ～Ⅻ）、`/lm` 10 個
   （ⅰ～ⅹ）五個分類；只有 ①～⑽ 這 30 個在 `/szq`＋`/szh` 相接時連續。
   數法：從 `symbols.rs` 的 `TABS` 取出 `name: "注音"`（`symbols.rs:82`）與
   `name: "編號"`（`symbols.rs:73`）的 `items` 陣列，逐項比對上游
   <https://github.com/rime/rime-prelude> 的 `symbols.yaml` `punctuator/symbols`
   段（`/zy`、`/sd`、`/szq`、`/szh`、`/hzh`、`/lmd`、`/lm`）。
   這些序列也可能是自然排序（注音本來就照聲母、韻母排）；目前程式註解只寫「分類
   參考」，沒有寫「序列參考」。待確認是巧合還是照抄：若是照抄，需把 RIME 列為資料
   來源並處理 LGPL-3.0，或重排成自己的順序。
3. **Inno Setup 翻譯檔（L-33）**：<https://github.com/jrsoftware/issrc>。
   `installer/languages/ChineseTraditional.isl` 來自 `jrsoftware/issrc` 的翻譯集（GoneTone 維護）。它只在建置時被 ISCC 讀取，字串會進
   `setup.exe`，但檔案本身不隨安裝包散布。Inno Setup 的授權是否要求在建置產物中署名，
   待確認。
4. **微軟注音行為**：`crates/ht-core/src/engine/prefix.rs` 與 `session/input_style.rs`
   對照微軟注音的前導字元與標點行為。行為本身不受著作權保護，未取用程式碼；列在
   第 17 節是為了完整，不需要授權檔。
5. **0c-ime 移植**：`crates/ht-tsf/` 多個檔案**起始自** 0c `platforms/windows/tsf` 的
   移植（`service.rs`、`candidate.rs`、`edit.rs`、`uielement.rs`、`keys.rs`、`session.rs`、
   `ipc.rs`、`privacy.rs`、`cuas.rs`、`langbar.rs`、`dll.rs`），之後經過多輪改寫，現況可能
   與上游大幅不同；`crates/ht-core/` 多個模組也標「對照前身」。0c-ime 與本專案同為
   Funmula／0C contributors 的 AGPL-3.0 著作，不是第三方；此列僅供追溯。
6. **Unicode 15.0 漢字區段**：`crates/ht-core/src/zh/han.rs` 固定了 Unicode 15.0
   Script=Han 的區段頭尾。這是事實性區段，不是程式碼；但 Unicode 資料檔的授權
   （Unicode-3.0）通常要求保留著作權聲明，是否需要在 `licenses/` 補一份待確認。

## 20. 評測配對統計工具（L-35，衍生程式碼）

- 來源：<https://github.com/Nanako0129/BopoMola>，commit
  `b310201fa2c3395e9a5d63eb7ac32b8faf3c872b`（2026-12-06）。
- 上游檔案：`tools/evalstats.py`（219 行，Python 標準庫）；規格在
  `docs/spec/evaluation.md` §2.3–2.5。
- 作者：Nyanako（GitHub `Nanako0129`）。上游 `LICENSE` 是 Apache-2.0 標準全文，
  沒有另外的 `NOTICE` 檔。
- 衍生檔案：`scripts/eval/stats.py`（本 repo 的評測配對統計工具）。
- 變更摘要（已修改，非原樣複製）：
  - 改名：`tools/evalstats.py` → `scripts/eval/stats.py`，錯誤前綴
    `evalstats:` → `stats:`。
  - `mde` 拆分：把檢定力計算與拒絕區域抽成 `mde_power`、`_mcnemar_rejects`，
    `mde` 只負責找最小淨值；`poisson_upper95` 改名 `garwood_upper`。
  - `main` 改成 ValueError 路徑：資料與參數錯誤統一由 `main` 接住，印
    `stats: …` 並以 1 結束；不再用 `argparse.error` 處理資料錯誤。
  - docstring、註解與 CLI 說明改寫成中文；新增測試 `scripts/eval/test_stats.py`
    （測試不是上游檔案，但會呼叫本機上游腳本當 oracle）。
  - `compare` 的輸出格式與數值刻意保持與上游逐位元組相同，作為行為對照。
- 授權：Apache-2.0；全文見 [`licenses/Apache-2.0.txt`](licenses/Apache-2.0.txt)
  （與 OpenCC、GPUI Kit、GPUI 共用同一份，沒有重複放置）。
- 散布條件：保留本節的出處、著作權與變更說明，並附 Apache-2.0 全文。本檔隨
  repo 與安裝包散布；上游 repo 本身不隨本專案散布。
- 授權相容性：Apache-2.0 可併入 GPLv3／AGPLv3；本專案整體仍是 AGPL-3.0-only，
  `scripts/eval/stats.py` 的衍生部分同時受 Apache-2.0 條款約束。
