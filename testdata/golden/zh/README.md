# 注音 golden baseline

> 現行入口：`cargo run -p ht-cli --release -- eval zh-golden`（43 例，CI gate）。
> 比對範圍：**逐步全比**（步數、preedit、游標 rune、候選清單順序與內容）
> 加 commit 串接。EVAL-2（2026-12-14）起不再只比 commit。
> 13 個案例因現行刻意行為漂移已重 bless，逐案理由見下方。
> 現行候選排序另由 `zh_golden_candidate_order_is_locked` 測試鎖住。
> 下方 Go 指令與 `engine.Handle`／`proto.Snapshot` 敘述是前身 `0c-ime`
> 的歷史紀錄，本 repo 沒有 Go 程式、不可執行；expected JSONL 仍是那時
> 錄下的協定快照（`revision`／`mode`／`handled` 不比）。

## EVAL-2 重 bless（2026-12-14）

用 `HT_BLESS_ZH_GOLDEN=1 cargo run -p ht-cli -- eval zh-golden` 只重寫不一致
的案例；重 bless 後 `eval zh-golden` 43/43（原本 30/43）。commit 串接全部
不變，13 個差異逐案確認是現行刻意行為：

| 案例 | 差異 | 理由 |
|---|---|---|
| `tone-refused-bell` | preedit 記 `ㄘㄨㄛˋ`（舊 `ㄘㄨㄛ`），游標多 1 | 現行聲調先進 preedit，被拒絕的音只是提示，不從字串移除 |
| `candidates-first-tone` | 游標 rune 0（舊 1）；候選含 `ru `、`ㄐㄧ`、`る ` | 候選模式游標停在片段起點；Mixed 會把英文／日文解讀一起列出 |
| `candidates-paging` | 同上的游標與候選集合；paging 後仍是完整清單 | 同上；現行不把頁面縮成舊的一頁 10 項 |
| `candidates-select-id` | select 後 preedit 仍是 `機`，Enter 才變 `基`；候選含 Mixed 解讀 | `select` 只更新高亮，`Enter` 才 `apply`（ST-4 兩段式） |
| `candidates-digit` | 數字選字同樣只高亮，preedit 未即時套用 | 同上；commit 仍是 `基` |
| `tab-completion` | 游標 rune 1（舊 2） | 前身把補全尾綴算進游標，現行游標停在實際組字結尾 |
| `tab-completion-cancel` | 游標 rune 1（舊 2） | 同上 |
| `learning-select-preference` | 7 步（舊 6）、游標停片段起點 | 前身把 `handled=false` 的連續 Down 折疊不記；現行每鍵一步 |
| `learning-forget-request` | 8 步（舊 7） | 同上，另加 forget request 一步 |
| `undo-learned-word` | 9 步（舊 8）；Shift+Delete 後 `井` 只移出第一群、仍在清單 | 同上；forget 寫 tombstone 並重排，不把仍在詞庫的詞硬刪 |
| `undo-custom-word` | preedit 直接合成 `世傑`，候選列片段替代（`傑`／`ㄐㄧㄝˊ`），Shift+Backspace 沒有整詞候選可刪 | 現行注音把自訂詞直接合成；反悔鍵只作用在高亮的自訂詞候選，commit 仍是空字串 |
| `shift-punct` | preedit 是實際送出的 `我<`（舊 `我，`） | Shift+符號直接送入字面，不再先顯示全形標點 |
| `fuzzy-select` | 游標 rune 0；候選含 Mixed 解讀；select 只高亮 | 同 `select` 語意與 Mixed 候選 |

重 bless 的步驟只記 preedit 內容（style 統一 `normal`）、游標與候選 `text`
（`id` 是序號）；`label`／`key` 不是行為門檻，不比。原本 30 個案例的檔案
不動。

這份 baseline 凍結注音輸入的協定層級行為：`cases.json` 的按鍵／請求序列經由正式引擎
（`engine.Handle` → `session.Handle`）執行，`expected/<case>.jsonl` 是每一步的 `proto.Snapshot` JSON。
T10 與 T20 重構後必須讓這裡的 diff 只剩預期的欄位變動。

## 檔案

- `cases.json`：案例、每一步的按鍵、每個案例的引擎設定。
- `data/lexicon.tsv`、`data/lm.tsv`：固定詞庫與語言模型。與 `build/data`、`data/` 無關，
  所以資料包改版不會讓行為 baseline 失敗；反過來說，這裡只證明行為沒變，不證明選詞品質。
- `expected/`：baseline 本體，`-update` 產生。

## 執行（歷史，前身 Go 版）

```sh
# 以下為前身紀錄，本 repo 不可執行；現行用 ht-cli eval zh-golden。
go run ./cmd/0c-golden            # 只比對（當時 CI 跑這個）
go run ./cmd/0c-golden -update    # 以目前行為重寫 expected
go test ./internal/golden/        # 同一份比對，含案例數與決定性檢查
```

`-update` 後必須在 PR 說明為什麼行為改變是預期的；沒有說明就代表退步。

## 案例寫法

`cases.json` 的每個 action 只能填一種：

| 欄位 | 意義 |
|---|---|
| `syllables` | 以標準排列的完整按鍵打出每個音節（含聲調），一步一個音節 |
| `bare` | 逐符號打，空白是空白鍵；給聲調選填與分隔鍵 `'` 使用 |
| `keys` | 逐字元送按鍵，例如 `ji3hellot ` |
| `key` | 送一個具名鍵（`Enter`、`Down`、`ShiftDelete`、`Ctrl+,`） |
| `request` | 直接送協定請求（`select`、`page`、`forget`、`toggle`） |

`options` 對應外殼在 `OpenSession` 前的設定；虛線功能用套件內固定的替身：

- `rerank`：固定評分器，候選文字含 `prefer` 任一項就加分，用來測重排呼叫路徑與否決規則。
- `punct`：固定補標點器，在最後一個漢字前插入 `mark`，用來測 `punct.Edit` 的驗證與套用。

`seed` 只在需要可重現的個人資料起點時使用（例如自訂詞）。神經與標點的替身不是模型，
不反映品質，只證明契約有被走過。
