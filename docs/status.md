# 目前狀態

最後更新：2026-12-14（對應版本 `0.4.9`）

這一頁只放現況與可查證的事實；版本細節見 [`CHANGELOG.md`](CHANGELOG.md)，模型與
資料見 [`models.md`](models.md) 與 [`port/data.md`](port/data.md)。

## 版本與規模

| 項目 | 現況 |
|---|---|
| 版本 | `0.4.9`（`Cargo.toml` 的 `[workspace.package] version`） |
| Rust | 1.100.0（`rust-toolchain.toml`） |
| workspace | 22 個成員，含 `ht-core`、`ht-engine`、`ht-tsf`、`ht-settings-ui`、`ht-cli` |
| 協定 | `PROTOCOL_VERSION = 7`（v7 凍結） |
| 安裝 | Inno Setup per-machine `setup.exe`，x64 與 x86 兩份 TSF DLL |

## 已接上的路徑

| 路徑 | 現況 |
|---|---|
| 注音 | 大千鍵盤、模糊音固定全開、候選分頁與四欄、個人化、簡繁轉換；游標可停在注音符號間、`-6`→而、徵召可改兆；golden 由 `ht-cli eval zh-golden` 驗收，CI 有 gate |
| 日文 | Mozc pack v2、統計解碼、逐鍵前綴早退、Jinen v2 small 門檻混合；互動神經等待上限 60 ms，預設 `ja_conversion = live` |
| Mixed | 注音／英文／日文共用一條切分管線；候選窗語言無關 |
| 前導字元 | `u` 查 Unicode、`b` 查 Big5 碼位 |
| 傳輸 | stdio、AF_UNIX local socket（Linux abstract namespace／macOS `/tmp/` 路徑）、Windows named pipe；每連線一個 worker |
| TSF | 組字、候選窗、滑鼠點選、虛線底線、Direct2D 自繪；x86／x64 |
| 引擎 | `--supervise` 單一實例與自動重啟；TIP 連不上時按需啟動 |
| 設定 | `settings.json`、引擎每秒 stat 熱重載、GPUI 設定程式 |
| 資料 | manifest 產生與驗證；模型與詞典隨安裝包散布 |

## 未完成

- Linux／macOS adapter：`ht-transport` 已支援 AF_UNIX local socket；Fcitx5／IBus／macOS adapter 尚未實作，未來用 `ht-fcitx5`／`ht-ibus`／`ht-macos`。
- 實機驗證：Windows 安裝、升級、反安裝、UWP／Office 相容性與日常使用。
- 簽章：目前產出未簽章 `setup.exe`；SmartScreen 與企業白名單會擋。
- 右文脈：Jinen prompt 只送左文脈，`max_context_chars.right` 目前沒有效果。
- 32 位元程式能否載入 x86 TSF，仍待實機驗證。
- 更新器：本版不做自動更新。
