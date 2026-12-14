# Contributing

文件總覽見 [`docs/`](../docs/)；本檔只列貢獻流程的硬性約定。

## 建置與測試

- Rust 工具鏈版本以 `rust-toolchain.toml` 為單一來源。
- 所有 cargo 指令加 `--locked`（CI 亦然）；改相依要同時更新
  `Cargo.lock` 與 `legal/RUST-THIRD-PARTY-NOTICES.md`
  （`python3 scripts/gen-rust-notices.py`）。
- 資料包不進 git。CI 的資料包 URL／SHA-256 是 workflow env 的寫死
  常數（`HT_DATA_BUNDLE_URL`／`HT_DATA_BUNDLE_SHA256`），更新資料包
  時兩個 workflow 一起改。

## 資料與授權

新增或替換任何散布的資料／模型前，先更新 `legal/README.md` 帳本與
`legal/THIRD-PARTY-NOTICES.md`，並確認 manifest catalog 收錄。
來源帳本（`sources/ledger.tsv`）的授權必須在白名單內、pin 不可是
TBD；ND／NC 授權資料不可併入詞庫。

## PR

- PR 會跑 installer 建置、Linux tarball smoke 與 Windows
  settings-ui 建置；未簽章 artifact 不能 publish（簽章只在發版）。
- 不要覆寫已存在的 GitHub Release（禁 clobber）；重發請 bump 版本。
