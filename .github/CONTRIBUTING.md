# Contributing

HachiType 是 Windows 優先的輸入法，核心以 Rust 實作，授權為
AGPL-3.0-only。送出貢獻即表示你同意以同一授權釋出你的變更。

文件總覽見 [`docs/`](../docs/)；本檔列出貢獻流程的硬性約定。

## 建置

Rust 工具鏈版本以 `rust-toolchain.toml` 為單一來源，所有 cargo 指令加
`--locked`（CI 亦然）。

```sh
cargo build --workspace
cargo check --workspace --all-targets
```

Windows 安裝包由 `installer/build.ps1` 建置；一般開發在 Linux 上就能
編譯與測試核心邏輯。`ht-settings-ui` 的 GPUI C 資源只能在 Windows
編譯，Linux 上請排除它（見 [`AGENTS.md`](../AGENTS.md) 的 Windows target
檢查指令）。

改相依要同時更新 `Cargo.lock` 與 `legal/RUST-THIRD-PARTY-NOTICES.md`
（`python3 scripts/gen-rust-notices.py`）。

## 測試

```sh
scripts/test-plan.sh --run   # 內圈：只跑受影響範圍（開發期間用這個）
cargo nextest run --workspace
cargo test --workspace --doc
python3 scripts/check-brand.py
```

- 需要外部資料的測試用 `ht_testdata::require_data!`：本機未設
  `HT_REQUIRE_DATA` 時缺資料印 `SKIP：` 跳過；CI 設
  `HT_REQUIRE_DATA=1`，缺資料直接失敗。不要用 `#[ignore]` 繞過。
- golden 題庫在 repo 的 `testdata/golden/`；注音 43 例由
  `cargo run -p ht-cli --release -- eval zh-golden` 驗收。
- 行為改變要附測試；golden 期望改變要在 PR 說明為什麼是預期的。
- 不要放寬既有斷言來讓測試變綠；門檻調整要有量測依據並寫進文件。

細節見 [`docs/port/testing.md`](../docs/port/testing.md)。

## 資料與授權

詞典、模型與完整題庫不進 git。預設找 repo 的兄弟目錄
`hachitype-data`，可用 `HT_TESTDATA`／`HT_DATA` 改路徑；取得方式與
目錄內容見 README 的「資料」一節。repo 內不得寫死開發機絕對路徑：
程式與腳本用相對路徑或環境變數，文件引用外部路徑要用佔位
（例如 `<資料根>`）並標明是外部參照。

新增或替換任何散布的資料／模型前，先更新 `legal/README.md` 帳本與
[`legal/THIRD-PARTY-NOTICES.md`](../legal/THIRD-PARTY-NOTICES.md)，並確認
manifest catalog 收錄。來源帳本（`sources/ledger.tsv`）的授權必須在
白名單內、pin 不可是 TBD；ND／NC 授權資料不可併入詞庫。

## PR 慣例

- 一個 PR 做一件事；標題說明行為改變，不只寫檔案名。
- 附上跑過的測試指令與結果；無法驗證的部分（例如沒有 Windows
  實機、沒有資料根）要明寫，不要假裝驗過。
- 評測數字要標明題庫、平台與調參集（tune／holdout／全集）；
  holdout 數字不得用於調參後宣稱盲測改善（見
  `scripts/eval/README.md`）。
- 文件與程式註解以繁體中文為主，沿用既有風格。
- 前身 `0c-ime` 的出處（`legal/`、`docs/history.md`、README 沿革）
  不得刪除或改名。

## CI 與發版

- PR 會跑 installer 建置、Linux tarball smoke 與 Windows
  settings-ui 建置。
- 沒有 `SIGNING_PFX_BASE64` 時可以發未簽章版，但 release notes 必須
  明寫「未簽章」；有 secret 而簽章或 `signtool verify` 失敗時，
  publish 直接失敗。
- 不要覆寫已存在的 GitHub Release（禁 clobber）；重發請 bump 版本。

專案內部的工作慣例（出貨 bin 與 dev 工具分界、checker 流程等）見
[`AGENTS.md`](../AGENTS.md)。
