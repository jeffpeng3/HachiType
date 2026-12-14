# 發佈流程

`ci.yml` 是唯一入口。push main 時 `check-tag` 與一組測試／建置 job 同時起步：
`linux-lint`（fmt、clippy、dev 工具的型別檢查、Windows target 型別檢查、授權
清單、品牌）、拆成兩半的 `linux` 測試（`1/2`／`2/2`）、`test-windows`、拆成
兩半的 `windows-msvc-1`／`windows-msvc-2`，以及併行的 `build-windows-x64`／
`build-windows-x86` 與 `build-linux`。x64／x86 只編譯，`build-windows` 收兩邊
artifact 做 Inno 打包。job 版面、時間預算與每一步的理由見 [`ci.md`](ci.md)。
build 只 `needs: check-tag`，不等測試；`publish` 等 `check-tag`、`linux`、
`linux-lint`、四個測試、打包 job 與 `install-smoke` 都成功才建立 GitHub Release。
帶版本標籤的 push 會在 `build-windows` 產出 setup.exe 後跑 `install-smoke`
（見〈Windows CI 驗證〉），安裝或反安裝失敗就不發版。
沒有版本標籤的 push 也會建 setup.exe 並跑 install-smoke，只是不發版：安裝器
自己就是最常壞的地方，等發版才發現的代價遠高於每次多花幾分鐘 runner。
`workflow_dispatch` 沒有額外 input，行為與 push main 相同但不發版。
所有發版 job 的 ref 都是 `refs/heads/main`。

`check-tag` 明確用 `fetch-tags: true` checkout，再主動 `git fetch --tags --force
origin`，用 `github.sha`（完整 SHA）搭配 `git tag --points-at` 找 `v*` 標籤；
查不到時等 3 秒重試 fetch，共三次。`push --follow-tags` 的 commit 與 annotated
tag 到達 runner 有 race，只靠 `git tag --points-at HEAD` 會漏掉（run 44888270175
就是這種情形）。job 的 `if` 不再檢查 `github.ref`：`on.push.branches: [main]`
已限制分支，改靠 `event_name == 'push'` 與 `has_tag` 判斷。

## 觸發方式

| 觸發 | 行為 | 建立 GitHub Release |
|---|---|---|
| push main（帶 annotated `v<version>` 標籤） | `check-tag` + 測試 + `build-windows-x64`／`build-windows-x86` 同時起步 → `build-windows` 打包 → `install-smoke` → `publish` | 是 |
| push main（無版本標籤） | `check-tag` + 測試 + `build-windows-x64`／`build-windows-x86` → `build-windows` → `install-smoke` | 否 |
| pull request | `check-tag` + 測試（PR 分支的快取是冷的，建置留給 push） | 否 |
| Actions → CI → Run workflow | `check-tag` + 測試 + `build-windows-x64`／`build-windows-x86` → `build-windows` → `install-smoke` | 否 |
| Actions → Release → Run workflow | `verify` → `windows` → `linux`（只產 artifact） | 否 |

`git push --follow-tags origin main` 把 commit 連同 annotated tag 一起推上 main，
所以 release 跑在 main scope，`release-*` 快取不再掛在 tag ref。
`ci.yml` 的 `workflow_dispatch` 沒有額外 input，手動觸發一定建 setup.exe 並跑
安裝 smoke。版本號取自 `Cargo.toml`，不會發 Release。`release.yml` 的手動觸發可以填 `data_bundle_url`、
`data_bundle_sha256` 覆寫 `ci/data-bundle.env` 的兩個值，適合換資料包來源。

## 版本號規則

- 唯一來源：`Cargo.toml` 的 `[workspace.package] version`。
- 標籤必須是 `v<version>`，而且與 `Cargo.toml` 完全相同；不同就讓 `check-tag`（CI）／`verify`（手動測試）失敗。
- 版本格式是 `x.y.z` 或 `x.y.z-<pre-release>`，例如 `0.1.0`、`0.1.0-rc.1`。
- Release 標題、artifact 名稱、setup.exe 檔名都用完整版本：
  - `hachitype-<version>-x64-setup.exe`
  - `hachitype-<version>-linux-x86_64.tar.gz`
  - `sbom-<version>.spdx.json`
- 手動觸發不會建立 Release；要發佈仍要在 main commit 上打 annotated tag，並用
  `--follow-tags` 一起 push。
- pre-release 版本的 GitHub Release 會標成 pre-release，不會蓋掉 Latest 版。

### pre-release 版本規則

setup.exe 的 `AppVersion` 與檔名可以帶 pre-release 後綴，但
`VersionInfoVersion` 只吃四段數字。兩者分開處理：

| 用途 | 值 | 來源 |
|---|---|---|
| git tag | `v0.1.0-rc.1` | 人工建立 |
| `Cargo.toml` version | `0.1.0-rc.1` | 必須與 tag 去掉 `v` 相同 |
| Release 標題／artifact 名稱／setup.exe 檔名 | `0.1.0-rc.1` | 完整版本 |
| setup.exe `AppVersion` | `0.1.0-rc.1` | 完整版本（`/DMyAppVersion=`） |
| setup.exe `VersionInfoVersion` | `0.1.0.1` | `check-tag`／`verify` 輸出三段，`build.ps1` 補上 rc 序號 |

規則：

- `check-tag`／`verify` 用 `^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$` 驗完整版本，接受 `-rc.1`。
- `iso_version` 是完整版本 `-` 之前的三段數字；Windows job 用 `-IsoVersion`
  傳進 `installer/build.ps1`。
- `build.ps1` 的 `-IsoVersion` 是選項，接受三段或四段。
  沒給時從 `Cargo.toml` 推導：正式版是 `x.y.z.0`，`x.y.z-rc.N` 是 `x.y.z.N`。
  給三段時補上從完整版本推出的 rc 序號，所以既有 CI 不必改。第四段只認
  `rc.<數字>`，其他 pre-release 要明確傳四段 `-IsoVersion`。本機建置不必手動指定。
- `ISCC` 的 `/DMyAppVersion=` 拿完整版本，`/DIsoVersion=` 拿四段版本；檔名、
  Release 標題與說明仍用完整版本。
- `AppId` 固定不變（`{{EF7AD1D4-1BA4-41AE-AD3A-768BEA4D64B4}`），Windows 靠它
  認出同一個程式的新版本。改了會變成兩個項目並存。
- 重裝時 `PrepareToInstall` 先停引擎，再讓舊 DLL／EXE 改名為 `.old-<時間戳>`。
  安裝程式不處理舊 MSI 或其他舊安裝項目。
- 版本一致性檢查沒有放寬：tag 去掉 `v` 仍必須等於 `Cargo.toml` 的完整版本。

發布 RC 的流程與正式版相同，只是 tag 帶後綴：

```sh
git tag -a v0.1.0-rc.1 -m release
git push --follow-tags origin main
```

## 出貨檔案與開發工具

出貨與開發用工具是兩份互不重疊的清單，分界由 Cargo 的 `dev` feature 與資料
manifest 的 `shipped` 決定，不靠人工比對：

| 產物 | 內容 | 由誰決定 |
|---|---|---|
| 資料包（`scripts/data-bundle.sh`） | 資料根目錄 `manifest.json` 的 `shipped: true` 項目與 `manifest.json` | `ht-data::manifest::CATALOG` |
| 安裝包 payload（`installer/build.ps1`） | `--bin` 清單的 5 支執行檔、2 份 `ht-tsf` DLL、`ht-tip-register.exe`、`post-install-doctor.ps1`、`data/` 的 `shipped` 檔、授權文件 | 同左（`$shippedBins` 是單一來源） |
| Linux tar.gz（`build-linux`） | `ht-engine`、`ht-cli`、`ht-settings-ui`、`LICENSE`、`NOTICE`、`legal/`、`docs/install.md` | 同左（`--bin` 清單） |
| 開發工具（不進任何出貨產物） | `candle-zh-check`、`ja-cost`、`ja-eval`、`jinen-eval`、`jinen-gate`、`settle-eval`、`zh-calibrate`、`zh-lexmerge`、`ht-jadic`、`ht-englishpack` | 各自 Cargo.toml 的 `[[bin]]` `required-features = ["dev"]` |

- `cargo build --release --workspace` 不建開發工具；`--features dev` 才建。
  `crates/ht-cli/tests/bin_features.rs` 用 `cargo metadata` 鎖住這份分界：漏標
  `dev` 會多建開發工具，把出貨 bin 標上 `dev` 會讓 `build.ps1` 直接報錯。
- 資料包的 `shipped` 清單與安裝包的 `data/` 由同一份 `ht-data::manifest::CATALOG`
  決定；`dev_only` 的檔（`models/zh-select/model.onnx`、轉檔中間的
  `model.safetensors`）不在 catalog，因此兩邊都不出現。
- `ci.yml` 的 `linux-lint` job 用 `cargo check --release --workspace --features dev`
  驗開發工具仍能編；實際執行由 `linux` 測試 job 的 `--features dev` nextest 覆蓋
  （`eval_ja_parity` 會 spawn `ja-eval`）。不上傳、不打包。`build-windows`／
  `build-linux` 維持不帶 feature。為什麼是 `check` 而不是 `build`、少驗了什麼，
  見 [`ci.md`](ci.md)。
- 需要跑開發工具的腳本要自己帶 `--features dev`：`scripts/prepare-zh-select.sh`
  （`candle-zh-check`）、`scripts/build_english_pack.sh`（`ht-englishpack`）。
- 出貨 bin 的既有行為與 profile（`strip`、`lto = "thin"`、`unwind`）不變；`dev`
  feature 是空開關（`ht-cli` 只多一條 `dep:ht-modelgen`），不拉任何新相依。

## 前置設定

### 1. 資料包（必要）

資料與模型不進 git，Windows runner 也沒有本機資料根。setup.exe 需要
資料根目錄，因此 build job 會下載一個預先打包的資料包。資料包設定是 repo 內
固定的 `ci/data-bundle.env`；缺檔、缺鍵、空值或格式不對時，`windows` job 直接
失敗，不會產出缺資料的安裝程式。

資料包來源只有一個：repo 內的 `ci/data-bundle.env`（兩個鍵 `URL=`、`SHA256=`）。
**不使用 repo secret，也不讀 repo variables**：workflow 直接讀這個檔，fork PR
也讀得到同一份。檔案格式（只接受 `KEY=value` 與 `#` 註解）與驗證規則見
`scripts/data-bundle-env.sh`。

`workflow_dispatch` 的 `data_bundle_url`／`data_bundle_sha256` 只是手動測試時的
覆寫：非空就蓋掉檔內的值，空的就沿用檔案值。覆寫值與檔案值都要通過同樣的格式
檢查，缺檔或缺值一樣失敗——覆寫不能救一份壞掉的檔案。

workflow 下載後會實際算 SHA-256；不一致就讓 job 失敗，錯誤訊息會印出預期與實際
值。SHA-256 一律必填，沒有「跳過雜湊檢查」的路徑。

CI 的 `linux`／`test-compat`／`windows-msvc-1/2`／`build-windows` job 也讀這同一份
檔案（`bash scripts/data-bundle-env.sh >> "${GITHUB_OUTPUT}"`，見 [`ci.md`](ci.md)），
不吃 `workflow_dispatch` 輸入。缺檔、缺值或 SHA 不符就讓 CI 失敗，不會退回沒有
資料的降級環境。CI 把找到的資料根目錄寫進 `HT_IMEDATA`，同時
寫進測試用的 `HT_TESTDATA`（`ht-testdata/`、`build-zh-bigram/manifest.json` 與
`ja-src/` 也在資料包裡，沒設 `HT_TESTDATA` 或漏了其中一個，資料測試會失敗），
並在 log 印出根目錄與 manifest 的 `version` 供核對。`linux` job 用
`scripts/verify-data-bundle-tests.sh` 在解開後的目錄上跑全量 nextest，順便驗
bundle 自足；這一步設 `HT_REQUIRE_DATA=1`，缺資料直接失敗，不會 skip。腳本
也可在本機直接驗壓縮檔或已解開的目錄：

```sh
HT_REQUIRE_DATA=1 scripts/verify-data-bundle-tests.sh /tmp/opencode/hachitype-data-0125.tar.zst
```

bundle 可以帶 test-only 資料（`ht-testdata/`、`ja-src/`、`build-zh-bigram/manifest.json`），
但這些不會列進根 manifest 的 `shipped: true`。`installer/build.ps1` 只複製 shipped
清單的 13 個檔案，payload 的 `data/` 不會出現 test-only 資料；`check-data-bundle.sh`
會比對 manifest 與 `installer/hachitype.iss` 的 `data/` 條目，避免兩邊走鐘。

`linux` job 另外跑一次 `cargo run -q -p ht-cli -- eval zh-golden` 當注音
golden gate：案例數必須是 43 且全部通過，否則 `ht-cli` 以非零 exit 結束，
CI 就紅。

解開後約 240 MB，因此 `linux`、兩個 `windows-msvc-*`、`build-windows` 都用
`actions/cache` 快取 `${{ runner.temp }}/hachitype-data`，key 直接綁
`hachitype-data-<runner.os>-<ci/data-bundle.env 的 SHA256>`：資料包沒換就整段跳過下載與解開，
換了 SHA 自然換 key、不必手動清。只有 `linux` 與 `build-windows` 負責存檔（各自對應
一個 `runner.os`），其餘 job 只還原，避免同一份快取被多個 job 同時上傳；PR 不存檔，
因為 PR 的快取只有自己讀得到。快取命中時不會跑原本寫 `HT_IMEDATA`／`HT_DATA_ROOT`
的那一步，改由緊接的「設定資料根目錄」負責。

資料包格式可以是 `.tar.zst`、`.tzst`、`.tar.gz`、`.tgz` 或 `.zip`，內容是資料
根目錄；上層多一層 `hachitype-data/` 也可以，workflow 會自動找有 `manifest.json`
的那一層。Windows runner 的 `tar` 若不支援 zstd，workflow 會退回 7-Zip；兩者都
沒有時請改用 `.tar.gz`。

Funmula 的 `zh-select` 依 MIT 全文（`legal/licenses/MIT-Funmula.txt`）可散布。打包前先
用 `scripts/prepare-zh-select.sh` 從固定 revision 的 ONNX 轉出 `model.q8_0.gguf`，並把
GGUF、`vocab.json` 與兩份 model manifest 變成 catalog 的 `shipped: true` 項目。原始
ONNX 與中間的 safetensors 會被刪掉；`zh-punct` 已於 2026-11-21 從 catalog 移除：

```sh
# 1. 轉檔並重算 manifest（需要 ht-cli；ONNX 缺席時腳本會抓並驗 SHA-256）。
scripts/prepare-zh-select.sh <資料根>

# 2. 打包。腳本只收 manifest 的 shipped: true 項目與 manifest.json。
HT_DATA_MANIFEST=<資料根>/manifest.json \
OUT_DIR=/tmp/opencode \
scripts/build-data-bundle.sh <資料根>
```

catalog 目前沒有 `shipped: false` 的下載項。`scripts/verify-bundle.py` 會把 GGUF、
`vocab.json` 與兩份 manifest 當成必須存在的隨附檔；缺席就擋下。引擎不再背景下載或
轉檔，安裝完第一次啟動直接載入 GGUF。

腳本用 `tar --sort=name`、固定 mtime、固定 UID/GID 與 `gzip -n`／`zstd -n`
讓同一份 manifest 產生相同 SHA-256。沒有 `zstd` 時會退回 `.tar.gz` 並在輸出
說明。檔名預設是 `hachitype-data-<manifest version>.tar.zst`。

workflow 會把 `-Manifest <資料根>/manifest.json` 傳給 `build.ps1`，直接複製這份
對完整資料根目錄產生的 manifest。payload 只複製 `shipped: true` 的檔案，所以
`model.q8_0.gguf`、`vocab.json` 與兩份 manifest 會進 setup.exe，原始 ONNX 不會。
如果沒有 `-Manifest`，`build.ps1` 會用 `ht-cli data manifest` 重新掃描資料根目錄；
那種情況資料包必須含上述四筆隨附檔。

### 2. 資料 bundle 託管

建議把 bundle 放在 Hugging Face 的 `jeffpeng3/hachitype-data` repo。若是 dataset
repo，URL 前面要加 `/datasets`。用固定 commit 的 URL，不要用 `main` 或可移動的
tag：

```text
https://huggingface.co/jeffpeng3/hachitype-data/resolve/<commit>/hachitype-data-<data-version>.tar.zst
```

HF 會把 `resolve` 轉到 CDN，`Invoke-WebRequest` 會跟隨 redirect。`<commit>` 是
上傳後的 commit SHA，內容不會因為之後 push 而改變。workflow 目前不帶 HF token，
所以 repo 必須允許 runner 匿名讀取；私有 repo 要先公開或另外加認證。

資料版本命名規則：

- 版本來源是 manifest 的 `version`，預設是產生當天的 UTC 日期 `YYYY-MM-DD`。
- 檔名用 `hachitype-data-<data-version>.tar.zst`，版本字元只留英數、`.`、`_`、`-`。
- 同一天要換資料時，重新產生 manifest 並指定遞增版本，例如
  `--version 2026-11-20.2`，不要覆蓋同名的舊 bundle。
- HF 上的 commit message 或 tag 可以用 `data-<data-version>` 方便人看，但 workflow
  的 URL 必須指向 commit。

資料變更時的步驟：

1. 用新的 `--version` 重新產生 manifest，確認 `shipped: true` 清單正確。
2. 跑 `scripts/build-data-bundle.sh`，記下輸出的 SHA-256、檔案大小與資料版本。
3. 上傳到 `jeffpeng3/hachitype-data`，取得上傳後的 commit SHA。
4. 更新 repo 內 `ci/data-bundle.env` 的 `URL=` 為
   `https://huggingface.co/datasets/jeffpeng3/hachitype-data/resolve/<commit>/hachitype-data-<data-version>.tar.zst`。
5. 更新同一份檔案的 `SHA256=` 為腳本印出的 SHA-256（64 位小寫十六進位）。
6. 手動觸發 CI 或 Release workflow 驗一次，確認 log 印出的「資料包 SHA-256 通過」
   雜湊與檔案值相同，且安裝包內的 `data/manifest.json` 版本正確。
7. 如果資料版本會影響使用者，更新 `docs/CHANGELOG.md` 與相關資料文件。

平常程式改版不需要換 bundle。只有 shipped 檔案內容、`shipped` 清單、manifest
版本或壓縮方式改變時才需要重新打包並更新 `ci/data-bundle.env` 的兩個值。只改
Rust 程式、文件或 CI 時，重用同一個 commit URL 與 SHA-256 即可。bundle 一旦上傳
就不要原地重壓；重壓會產生新檔與新 SHA，應視為新的資料版本。

### 3. 簽章（選用）

沒有簽章 secret 時流程照常完成，Release 說明會標「未簽章」。要開啟簽章，設定：

| Secret | 內容 |
|---|---|
| `SIGNING_PFX_BASE64` | PFX 檔的 base64（單行，不要換行） |
| `SIGNING_PFX_PASSWORD` | PFX 密碼；沒有密碼可留空 |

```sh
base64 -w0 hachitype.pfx > hachitype.pfx.b64
# 或 macOS：openssl base64 -A -in hachitype.pfx -out hachitype.pfx.b64
```

有 `SIGNING_PFX_BASE64` 時，CI-2 之後由 `sign-windows` job 簽章（`build-windows`
本身不再拿 secret）：PFX 寫到 runner 暫存目錄 → `Import-PfxCertificate` 匯入
`CurrentUser\My` → Windows SDK 的 x64 `signtool.exe` 用 thumbprint 簽
`setup.exe`（時間戳預設 `http://timestamp.digicert.com`）→ `signtool verify`
→ `finally` 用 `Remove-Item` 刪掉 PFX，並從憑證庫移除憑證。

payload 內的 exe／dll 不再逐檔簽章：`build-windows` 沒有 secret，
`build.ps1 -Stage Package` 只組 payload 與跑 ISCC。這是 CI-2 最小權限的取捨，
記錄在 [`ci.md`](ci.md) 的 CI-2 段落。
需要「解開安裝包後每個檔都有簽章」時，本機仍可直接帶 `-Certificate` 跑
`installer/build.ps1`（行為不變）。

要關閉簽章，刪掉 `SIGNING_PFX_BASE64` secret。沒有 secret 時允許發未簽章
版，但 Release 說明會標「未簽章」（`scripts/release-notes.sh` 產生）。若
secret 存在但找不到 `signtool.exe`、簽章失敗或 `signtool verify` 失敗，
`sign-windows` 直接紅，`publish` 也會由 `scripts/signing-policy.sh` 拒絕；
這是刻意的，避免把「以為簽了」的檔案發出去。

驗證簽章（Windows）：

```bat
signtool verify /pa /v hachitype-<version>-x64-setup.exe
```

## Job 內容

| Job | 產出 |
|---|---|
| `check-tag` | `fetch-tags: true` + `git fetch --tags --force origin`，用 `github.sha` 比對 `v*` 標籤（最多三次，間隔 3 秒）；輸出 `has_tag`／`version`／`iso_version` |
| `linux-lint` | fmt（含 installer 獨立 workspace）→ clippy → `cargo check --release --workspace --features dev` → Windows target 型別檢查 → 授權清單 → 品牌掃描 → SBOM 產生檢查 → 三支腳本案例測試；不需要資料包，與測試平行 |
| `security-audit` | `cargo audit`（RustSec advisory DB）；只讀 `Cargo.lock` |
| `linux`（測試 1/2、2/2） | 下載資料包 → 全量 nextest（`--features dev --partition slice:N/2`）→ 掃 `NEXTEST_LOG` 驗真實資料測試 → 注音 golden／Doctest／partition 覆蓋驗證（只在 1/2）；舊快取由 `cache-prune` 清理；見 [`ci.md`](ci.md) |
| `windows-msvc-1`／`windows-msvc-2`（測試） | 兩個平行 job，各跑 `cargo nextest run --workspace --no-fail-fast --partition slice:1/2`／`slice:2/2`；建置與資料包步驟相同，1/2 另外跑 Doctest 與 partition 覆蓋驗證，2/2 只還原快取（見〈Windows 測試拆分〉） |
| `test-windows`（測試） | 所有 push／PR；`cargo test --workspace --exclude ht-settings-ui` → Windows 專屬 crate 的 clippy → i686 型別檢查 → `installer/ht-tip-register` 的 fmt／clippy／test |
| `build-windows-x64` | `needs: check-tag`，與測試同時起步；`installer/build.ps1 -Stage X64` 只編譯五支 exe、x64 `ht_tsf.dll` 與 `ht-tip-register`，產物放 `target/installer-input/x64`（含 `sha256sums.txt`）後上傳；不碰資料包 |
| `build-windows-x86` | `needs: check-tag`，與 x64 平行；`-Stage X86` 只編譯 i686 `ht_tsf.dll`，上傳 `target/installer-input/x86` |
| `build-windows`（打包） | `needs: [check-tag, build-windows-x64, build-windows-x86]`；下載兩邊 artifact → 資料包並驗 SHA → `verify-bundle.py` → Inno Setup 6 → `installer/build.ps1 -Stage Package -IsoVersion <x.y.z>`（驗 `sha256sums.txt`、腳本補 rc 序號）→ 未簽章 setup.exe、checksum、`data-manifest.json`；每次 push main 與 `workflow_dispatch` 都跑 |
| `sign-windows` | `needs: [check-tag, build-windows]`；有 `SIGNING_PFX_BASE64` 才簽 `setup.exe` 並 `signtool verify`，`finally` 刪 PFX；輸出 `windows-signed-<version>` 與 `signed`／`signing_requested` |
| `install-smoke` | `needs: [check-tag, build-windows, sign-windows]`，條件同打包 job；下載 `windows-signed-<version>` → 靜默安裝 → 跑 `post-install-doctor.ps1` → 斷言 TSF profile 機碼與語言清單 → `unins000.exe` 反安裝 → 斷言清乾淨 |
| `build-linux` | `needs: check-tag`，與測試同時起步；GPUI 系統依賴 → `cargo build --release -p ht-engine -p ht-cli -p ht-settings-ui` → tar.gz 與 checksum → `smoke-linux-tarball.sh` |
| `linux-tarball-smoke`（PR） | `needs: check-tag`、只在 `pull_request`；建三支出貨 bin → `pack-release.sh` → `smoke-linux-tarball.sh`，不上傳 artifact |
| `cache-prune` | main push 收尾清理舊快取（`needs: [linux, build-linux]`、`always()`）；唯一有 `actions: write` 的 job |
| `publish` | `needs: [check-tag, linux, linux-lint, security-audit, windows-msvc-1, windows-msvc-2, test-windows, build-windows, sign-windows, build-linux, install-smoke]`；全部成功才下載 artifact、跑簽章政策、產生 SBOM、建立或更新 GitHub Release（不 `--clobber`） |

Windows 建置必須指定 target（`--target x86_64-pc-windows-msvc`），否則 `build.ps1`
的 payload 路徑會不符。執行檔與兩支 TSF DLL 都用 `--release`，產物在
`target/<triple>/release`（x86 DLL 在 `target/i686-pc-windows-msvc/release`）。
`build.ps1` 找不到目錄就直接失敗。CI 的 `-Stage X64`／`X86` 只編譯並把產物
集中到 `target/installer-input`；不給 `-Stage` 時是 `All`，仍是原本的一條龍，
本機與 `release.yml` 不用改。

`Cargo.toml` 的 `[profile.release]` 開 `strip = "symbols"`、`lto = "thin"`，`codegen-units` 維持預設 16，panic 維持預設 `unwind`：TSF DLL 用 `catch_unwind` 攔下 COM 邊界的 panic 回 HRESULT，不能改成 abort，單一 profile 也不用在 Windows 多編一份依賴圖。執行檔不被宿主載入，`ht-engine`、`ht-cli`、`ht-engine-launcher`、`ht-tsf-smoke` 在 `main` 裝 `ht_platform::install_panic_hook`：panic 時印一行 log 後 `abort()`，結束碼 SIGABRT（134），stderr 不印 backtrace；`ht-tsf` 不裝（見 `crates/ht-platform/src/panic_hook.rs` 的模組註解）。注意 cargo 對 `cdylib + rlib` 的 unit 在 windows-msvc 不會傳 `-C lto=thin`，同圖的相依也跟著拿不到 bitcode；COM 外殼因此拆到 `ht-tsf-dll`（只產 cdylib），`ht-tsf` 只留 rlib，DLL 現在真的吃到 thin LTO，x64 的 exe 與 DLL 也在同一次 `cargo build` 建完。`installer/ht-tip-register` 是獨立 workspace，`[profile.release]` 寫在它自己的 `Cargo.toml`。

`+crt-static` 是 Windows 出貨條件，TSF DLL 不能依賴 `vcruntime140.dll`。旗標統一放在 `.cargo/config.toml` 的 `[target.x86_64-pc-windows-msvc]` 與 `[target.i686-pc-windows-msvc]`；`build.ps1` 的 `cargo build` 依照這組 rustflags，不會因 `RUSTFLAGS` 變動而全量重編。資料驗證改走 Python 後，workflow 不再為了驗證單獨編一次 `ht-cli`。

Windows 的 Python 輸出必須是 UTF-8。Windows job 設 `PYTHONUTF8=1`，`build.ps1` 另外設 `PYTHONIOENCODING=utf-8`，避免 Python 3.12 的 cp1252 讓 `check-payload.py` 與 `verify-bundle.py` 印中文時失敗。

build job 不跑 `cargo fmt`、clippy、test；那些由 `ci.yml` 在日常 push／PR 負責。`verify` 當初的 `cargo test --workspace --release` 已移除：CI 在 push main 時跑過同一批測試，release profile 重跑只是多花 8～9 分鐘。

`publish` 直接宣告 `needs: [check-tag, linux, linux-lint, windows-msvc-1, windows-msvc-2, test-windows, build-windows, build-linux, install-smoke]`：check-tag 失敗、任一測試或 lint 失敗、安裝或反安裝失敗，或沒有版本標籤時都不會發版。`build-windows-x64`／`build-windows-x86`／`build-linux` 只 `needs: check-tag`，與測試同時起步；`build-windows` 等兩邊編譯完才打包，`install-smoke` 再等 setup.exe 產出。`release.yml` 已移除 `workflow_call`，`workflow_dispatch` 只產 artifact，供手動測試 build。

### Windows 測試拆分（nextest slice partition）

0.3.4 的 `windows (msvc)` 一個 job 跑 2783 條 nextest 測試，上限 50 分鐘，
每加一包測試就往上限推。基線一律用 **run 48470387909 的 attempt 2：24:08**
（2783/2783 全過）。同一個 run 的 attempt 1 是重跑前那一次（27:36＝job 的
`started_at`→`completed_at`，log 的 step 加總 27:32），2782 passed／1 failed：
`ht-engine::prewarm` 的 CPU 5.27 s 超過 5 s 門檻（wall 只有 3.5 s，平行負載造成
的偽失敗），exit 1 後才重跑；拿 27 分半那次當基線會把節省時間估多約 4 分鐘，不要用。
現在拆成 `windows-msvc-1`／`windows-msvc-2` 兩個平行 job，同一個 commit、
同一批測試，各跑 `--partition slice:1/2` 與 `slice:2/2`。

- `slice` 是對所有 binary 的測試一起 round-robin 切片，兩邊數量最接近；`count`
  是每個 binary 各自 round-robin，binary 個數為奇數時每一條都把多出來的那一側
  給 shard 1，實測偏 53 條。`hash` 數量也接近（差 3 條），但耗時偏 450 秒（24%）：
  幾條特別慢的 `*_data` 整合測試剛好都在同一邊。`slice` 讓每個 binary 都有一半
  落在兩邊，慢測試也跟著分散，耗時差只有 72 秒（3.5%），所以選 `slice`。
- 平衡比較（0.3.4 的 2783 條測試；清單與逐條耗時都取自 run 48470387909 的
  Windows log，partition 依 nextest 0.9.152 的分派規則計算）：

  | 切法 | 1/2 測試數 | 2/2 測試數 | 1/2 累計耗時 | 2/2 累計耗時 |
  |---|---|---|---|---|
  | `count:1/2` | 1418 | 1365 | 2397 s | 1771 s |
  | `hash:1/2` | 1390 | 1393 | 1859 s | 2309 s |
  | `slice:1/2` | 1392 | 1391 | 2048 s | 2120 s |

- 兩個 job 都建置整個 workspace（`--partition` 只在執行時過濾），所以建置與
  固定開銷不會變少，總時間不會剛好砍半。以上一次 run（attempt 2）的 step 時間估算：
  checkout＋工具鏈＋rust-cache＋資料包約 155 秒、建置約 190 秒、測試並行度約 4，
  兩邊各約 512／530 秒，1/2 再加 Doctest 約 50 秒與覆蓋驗證約 1 分鐘 →
  單邊約 15～16 分鐘，比 24:08 少約 8～9 分鐘。
- 覆蓋是硬性要求：1/2 的「驗證 partition 覆蓋」步驟每次實際 `cargo nextest list`
  三次（完整、1/2、2/2），用 `sort` + `comm` 比對清單，相加不等於完整清單、
  交集非空或有測試漏掉就讓 job 紅。nextest 的 partition 本身保證不漏不重，
  這步是防止升級 nextest 或改指令時悄悄失效。
- 快取：兩個 job 共用 `ci-windows` 這個 key（建置產物相同），只有 1/2 存檔，
  2/2 `save-if: false` 只還原，避免兩個 job 同時上傳同一份快取。

## Windows CI 驗證

Windows 的程式有 66 處 `#[cfg(windows)]`，Linux 的 `cargo test` 完全看不到；
`windows` job 只跑 x64 的 `cargo test --workspace`。以下兩個 job 補上其餘驗證。

### `test-windows`

所有 push 與 pull_request 都跑，不只在 tag，所以一般 PR 就會擋下 Windows 迴歸。
它**不下載資料包**：需要資料的測試由 `require_data!()` 判斷，缺資料就 skip；
資料內容的正確性由 `linux`／`windows` 的完整測試負責。步驟：

1. `cargo test --workspace --no-fail-fast --exclude ht-settings-ui`。`ht-settings-ui`
   依賴 GPUI，與 Linux job 一樣排除；`--no-fail-fast` 讓一次 run 看到所有失敗的 crate。
2. `cargo clippy -p ht-tsf -p ht-tsf-dll -p ht-transport -p ht-tsf-register -p ht-tsf-smoke -p ht-cli --all-targets -- -D warnings`。
   Linux 的 `--workspace` clippy 只編得到非 Windows 分支，這一步才檢查 Windows 專屬程式。
3. `cargo check -p ht-tsf -p ht-tsf-dll -p ht-tsf-register -p ht-tsf-smoke --all-targets --target i686-pc-windows-msvc`。
   32 位元 TSF DLL 的型別檢查；不連結，實際 DLL 由 `build-windows-x86` 建置。
4. `cargo test --manifest-path installer/ht-tip-register/Cargo.toml --all-targets`。
   `installer/ht-tip-register` 有自己的 `[workspace]`，不在 `--workspace` 裡。

快取用 `shared-key: test-windows`，與 `ci-windows`／`release-windows-*` 分開：
這支 job 會建 i686 產物，混用會讓另外兩個 job 還原到不對的 target 目錄。

### `install-smoke`

在每次 push main 與 `workflow_dispatch` 時跑
（`needs: [check-tag, build-windows]`，條件與打包 job 相同），拿
`windows-setup-<version>` artifact 做一次真的安裝：

1. `setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=%TEMP%\install.log`，
   自己等 10 分鐘，超過就中止並印 log 最後 60 行；結束碼只接受 `0`。
2. 斷言 `C:\Program Files\hachitype\` 有 `ht-tsf.dll`、`ht-tsf-x86.dll`、`ht-engine.exe`，
   並斷言 `%LOCALAPPDATA%\hachitype\doctor\last.txt` 不存在：安裝後診斷是 `[Tasks]`
   的 `smoke`，預設不勾，`/VERYSILENT` 不會執行，所以安裝期不該留下紀錄。
3. 自己以原使用者身分執行 `C:\Program Files\hachitype\post-install-doctor.ps1`，參數
   `-NoUi -ExitWithSmokeCode`，也就是安裝器用的同一支腳本；這一步不依賴安裝期
   `[Run]`。它會把 `<時間>.json`、`<時間>.log` 與
   `last.txt` 寫到 `%LOCALAPPDATA%\hachitype\doctor\`；CI 從 `last.txt` 最後一行
   取得 log 路徑，複製成 `%TEMP%\smoke.err.log` 與 `%TEMP%\smoke.json`，並保留
   `%TEMP%\doctor-last.txt`。`ht-tsf-smoke` 超過 120 秒會被腳本中止並記成 FAIL。
   斷言 schema 是 `hachitype-doctor/1`、`ok` 為真，而且 `install.files`、
   `registry.tip`、`profile.machine`、`profile.user`、`profile.language_list`
   這五項的 status 必須是 `pass` 或 `warn`。13 項檢查的意義見
   `docs/port/tsf-smoke.md`。
4. 用 PowerShell 直接斷言註冊狀態（與 doctor 的第 9 到 11 項互相備援）：
   - `HKLM:\SOFTWARE\Microsoft\CTF\TIP\{2F6B41D8-9E07-4C3A-B5F1-8D2C6A9E0473}\LanguageProfile\0x00000404\{C4E8D217-5B3F-4A96-8E0C-7F1A2B3D4E56}`
     存在，`Enable` 為 `1`。
   - 同一路徑用 `reg query /reg:32` 也查得到。CTF 機碼不是 WOW64 轉向機碼，
     兩個檢視應該看得到同一份；查不到代表 32 位元程式載入不到輸入法。
   - `Get-WinUserLanguageList` 的 `InputMethodTips` 含 `0404:` 加同一個 profile GUID。
     `user-install` 以 `runasoriginaluser` 執行，這一步是同一個使用者。
5. 反安裝前先 `Stop-Process ht-engine -Force`、`Stop-Process explorer -Force`，等 3 秒，
   讓 TSF DLL 不再被載入；runner 上重開 explorer 不影響後續步驟。
6. `{app}\unins000.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=%TEMP%\uninstall.log`，
   同樣等 10 分鐘；結束碼只接受 `0`。
7. 斷言 `C:\Program Files\hachitype` 消失、解除安裝登錄沒有「HachiType」、Run 值
   `hachitype-engine` 不存在，profile 機碼在 64 位元與 32 位元檢視都不存在。

### 失敗時去哪裡看

- 先看 job log：setup.exe／unins000.exe 非 0 結束碼會直接印出
  `install.log`／`uninstall.log` 最後 60 行。Inno 的 log 會列出
  `PrepareToInstall` 的讓路結果與 `machine-register` 的結束碼。
- `if: failure()` 會先從 `%LOCALAPPDATA%\hachitype\doctor\` 收集當次 `last.txt`
  與 json，再上傳 artifact `install-smoke-logs-<version>`，內含
  `install.log`、`uninstall.log`、`doctor.json`、`smoke.json`、
  `smoke.err.log`、`doctor-last.txt` 與 `tsf.log`。即使「安裝後 doctor」失敗或
  還沒跑，也拿得到當次診斷結果。
- `doctor.json`／`smoke.json` 的 `checks` 陣列會指出哪一項 status 是 `fail`，
  `fix` 欄位給修復指令；對照 `docs/port/tsf-smoke.md` 的 13 項檢查與可能原因。
  `doctor-last.txt` 是 `%LOCALAPPDATA%\hachitype\doctor\last.txt` 的副本，最後一行
  指向原始 `.log`，但在 artifact 內要看的是複製出來的 `smoke.err.log`。
- `test-windows` 的失敗都在 job log：cargo test 的 crate 與測試名、clippy 的
  `-D warnings` 位置、i686 check 的型別錯誤。

`install-smoke` 在 `publish` 的 `needs` 裡：安裝、`ht-tsf-smoke`、profile 與語言
清單斷言、反安裝只要有一項失敗，就不會建立 Release。代價是發版多等一次 Windows
安裝與反安裝（約 5 到 10 分鐘）。

## 建置快取

release 與 CI 都用 `Swatinem/rust-cache@v2`。

| Workflow | Job | shared-key | cache-all-crates |
|---|---|---|---|
| `ci.yml` | `linux-lint` | `ci-linux-lint` | `true` |
| `ci.yml` | `linux`（測試 1/2、2/2） | `ci-linux` | `true` |
| `ci.yml` | `windows-msvc-1`／`windows-msvc-2`（測試） | `ci-windows` | `true` |
| `ci.yml` | `test-windows`（Windows 測試） | `test-windows` | `true` |
| `ci.yml` | `build-linux` | `release-linux` | `false` |
| `ci.yml` | `build-windows-x64` | `release-windows-x64` | `false` |
| `ci.yml` | `build-windows-x86` | `release-windows-x86` | `false` |
| `ci.yml` | `build-windows`（打包） | — | — |
| `release.yml`（手動測試） | `linux` | `release-linux` | `false` |
| `release.yml`（手動測試） | `windows` | `release-windows` | `false` |

CI 連 workspace crate 的產物一起快取：每個 commit 通常只改幾個 crate，還原後 cargo 只
重編改到的。release 只快取依賴，release 產物一份太大，每個 tag 存一份會擠掉其他快取。
`linux` 的兩個 slice 共用 `ci-linux`，只有 1/2 存檔：兩邊同時上傳同一份 2～3 GB
的 target，另一邊一定輸，白花 1～3 分鐘。`linux-lint` 另外一份 `ci-linux-lint`，
理由見 [`ci.md`](ci.md)。

`linux` 與兩個 `windows-msvc-*` 在測試前下載與 release 相同的資料包；設定來自 repo 內的
`ci/data-bundle.env`，fork PR 也讀得到。資料包本身不快取，每個 job 都重新下載並驗 SHA-256。
`test-windows` 不下載資料包：它驗的是 Windows 上編得過、跑得動，需要資料的測試由
`require_data!()` 判斷後 skip。

`linux（tar.gz）` 用自己的 `release-linux` 快取。`verify` 已不再編譯，既不裝工具鏈
也不掛 rust-cache，不會再先寫一份快取給打包 job。CI 是 debug profile，
`target/debug` 與 `target/release` 的產物不能互換，所以 `ci-*` 與 `release-*` 不共用。

第一次跑一定不會命中，這是正常的：job 照常編譯，結束後才存檔。CI 的第一個 commit 存
一份新快取；之後的 commit key 不變（key 不含 commit SHA），還原同一份再增量重建，後續
存檔會被跳過（cache 不可覆寫，post step 只印 warning）。`Cargo.lock` 或 rustc 版本
一變，key 才改變、存新的一份。

確認命中與否，開 run 的 log 找這幾行：

```text
Cache not found for input keys: ...      # 第一次，miss
Cache restored from key: ...             # 之後，hit
Cache saved with key: ...                # 存檔
Cache Size: ~NNN MB (NNNNNNNN B)         # 這次存了多大
```

`release-*` 快取現在寫在 `push main` 的 main scope：`build-*` 跑在 `ci.yml` 的
`refs/heads/main`，不同版本共用同一份快取，不再有 tag scope 每次 miss 的問題。
不需要暖機，也不需要手動 `workflow_dispatch`。

快取上限是每個 repo 10 GB（超過按最久未存取淘汰，7 天沒用到自動刪）。本機 debug 建置
量到 38 個測試執行檔共 4.5 GB，CI 的快取估計每個 OS 2–4 GB（壓縮後），Linux 加 Windows
可能吃掉一半以上的額度。接近上限時先把 `ci-windows` 的 `cache-all-crates` 改成
`"false"`，再不夠才關 `ci-linux` 的；release 的三個 job 維持只快取依賴。

快取清理由 `scripts/cache-prune.sh` 執行：先照 family 上限與閒置天數算出刪除清單，再看執行後
預估是否超過總量上限 8 GB。超標時從剩下的快取依建立時間由舊到新追加刪除，直到低於 8 GB
或沒有可刪的為止。`cache-prune.yml` 每天 03:00 UTC 真的刪一次，手動 dispatch 預設 dry-run。

總量壓力下改用 `PROTECTED_HOURS`（預設 1 小時）當保護窗。原本 6 小時的保護窗適合一週一版，
不適合每天多次發版：rc.4／rc.5／rc.7 在 1～5 小時內接連產生，六個 tag 快取全部落在 6 小時
保護窗裡，清理完全沒作用，總量卡在 9.58 GB / 10 GB。1 小時只擋住並行 run 正在寫入的項目，
其餘照新舊釋出空間。`MAX_TOTAL_GB` 設 0 或 -1 可關閉總量規則，也可改用
`--max-total-gb N`、`--protected-hours N` 覆寫。判定與結果會寫入 step summary，
`ci.yml` 即使 `continue-on-error` 也看得到。

## 快取與發版流程

### 發現：tag scope 讓 Windows job 每次都 miss（已修正）

rc.5 與 rc.7 的 `windows` job log 都印出 `No cache found.`。跑完後
`Post Run Swatinem/rust-cache` 又存了一份 967 MB 快取，等於每次重蓋。

key 的組成欄位相同：

```text
Restore Key: v0-rust-release-windows-Windows_NT-x64-ea627442
Cache Key:   v0-rust-release-windows-Windows_NT-x64-ea627442-9e16f66d
```

差別在 scope。以前 release 由 `push tag v*` 觸發，快取寫在該 tag 的 scope；GitHub
只允許從同一 ref 或預設分支 `main` 還原。下一次 tag 是新 ref，讀不到前一個 tag 存的
快取，所以每次都 miss。

rc.7 windows job 的實際時間分佈：

| 步驟 | 時間 |
|---|---:|
| 驗證資料包（x64 release 建 `ht-cli`，舊流程） | 5m55s |
| 建置 MSI（x64 五個 crate + i686 `ht-tsf` + helper + 900 MB payload + WiX） | 19m19s |
| 存快取 | 59s |

現在驗證資料包改走 `scripts/verify-bundle.py`，不再單獨編 `ht-cli`，這一步從約 6 分鐘
降到幾秒；`verify` job 也不再跑 release 測試或寫入 `release-linux`。

release 改由 `ci.yml` 在 `push main` 時呼叫後，ref 固定是 `refs/heads/main`，
`release-windows`／`release-linux` 都寫在 main scope，後續版本直接命中這份快取。

### 操作順序

1. 版本號與 `Cargo.toml` 改好、commit 並 push 到 `main`，等 CI 測試通過。
2. 在剛 push 的 commit 上建立 annotated tag，連同 commit 一起推上 main：

   ```sh
   git tag -a v<version> -m release
   git push --follow-tags origin main
   ```

   `--follow-tags` 只推 annotated tag，所以必須用 `-a`；lightweight tag 不會被推上去，
   `check-tag` 也看不到它。tag 比 commit 晚到 runner 時，`check-tag` 會主動 fetch
   並重試三次。
3. `ci.yml` 的 `check-tag` 抓到 tag 後，`build-windows-x64`／`build-windows-x86`／
   `build-linux` 與三個測試同時起步；兩邊編譯完成後 `build-windows` 打包，
   再跑 `install-smoke`；`publish` 等三個測試、打包與安裝 smoke 都成功。build
   與 publish 都跑在 main scope。
4. 檢查 `publish` 建立或更新的 Release assets、說明與 checksum。

`workflow_dispatch` 不會建立 GitHub Release；`release.yml` 已移除 `publish` job 與
`workflow_call`，只留手動測試 build。CI 的 `publish` 只靠 `event_name == 'push'` 與
`has_tag` 判斷，可以重複跑同一個 tag。

bump 版本會改 `Cargo.lock`，精確 key 末段的 hash 跟著變。
`Swatinem/rust-cache` 還原時先用 restore key 前綴比對，仍會命中先前存的那份；
差別只是 `Cargo.lock` 變動部分的增量 rebuild。

## Artifact 內容

### Windows

| 檔案 | 內容 |
|---|---|
| `hachitype-<version>-x64-setup.exe` | per-machine Inno 安裝程式：七個程式、資料 manifest 與 15 個 shipped 資料檔、`LICENSE`／`NOTICE`／兩份第三方聲明與 17 份授權全文；AppId 固定，升級靠它 |
| `hachitype-<version>-x64-setup.exe.sha256` | setup.exe 的 SHA-256（有簽章時是簽章後的檔案） |
| `data-manifest.json` | 安裝包內資料 manifest 的副本，publish 用它填 Release 的資料版本 |
| `sbom-<version>.spdx.json` | `scripts/gen-sbom.py` 從 `Cargo.lock` 產生的 SPDX 2.3 SBOM（CI-7） |

setup.exe 的完整建置、簽章與安裝／升級／反安裝只能在 Windows runner 做；本機
Linux 沒有 ISCC，能做的只有 `.iss`、payload 與 manifest 的靜態一致性檢查：

```sh
HT_DATA_ROOT=<資料根> bash installer/validate-linux.sh
```

這支腳本會比對 `[Files]` 的 Source、`build.ps1` 的 staging、manifest 的
`shipped: true` 清單與授權文件；有 payload 時再跑 `check-payload.py` 的大小與
SHA-256 檢查。它不編譯 setup.exe。

### Linux

```text
hachitype-<version>-linux-x86_64/
  bin/ht-engine
  bin/ht-cli
  bin/ht-settings-ui
  LICENSE
  NOTICE
  legal/
  docs/install.md
```

tar.gz 旁附 `.sha256`。Linux 版沒有 Fcitx5／IBus 整合，`ht-settings-ui` 執行時
需要 X11／Wayland、libxkbcommon 與 fontconfig；發佈前在乾淨的桌面環境跑一次
`ldd` 或實際開窗確認。

## 可重現建置（同一 commit 重跑）

v0.4.2 發版後用 `gh run rerun --job` 重跑 `build-windows`，同一個 commit 的
四個資產 SHA-256 全部改變。原因是三個獨立的時間戳來源，不是原始碼差異：

| 產物 | 差異來源 | 修法 |
|---|---|---|
| `ht-tsf.dll`／`ht-engine.exe` 等 PE | MSVC `link.exe` 把連結當下時間寫進 PE 的 `TimeDateStamp`；PDB 的 CodeView 記錄（RSDS 的 GUID）也每次不同 | `/Brepro`（時間戳改成內容雜湊）＋`/DEBUG:NONE`（不產生 PDB、不留 GUID） |
| `hachitype-<v>-linux-x86_64.tar.gz` | `tar -czf` 把 staging 目錄的當下 mtime、建置機的 uid/gid 寫進標頭，gzip 又寫入自己的時間戳；項目順序依檔案系統 | `scripts/pack-release.sh`：`--sort=name`、`--mtime=@SOURCE_DATE_EPOCH`、owner/group 0、`gzip -n` |
| `hachitype-<v>-x64-setup.exe` | 取決於 payload 與 Inno 本身 | payload 已可重現；Inno 不可重現，CI 不重跑 ISCC，只寫 payload 逐檔 SHA-256 與 x64／x86 artifact 清單交叉核對（見下） |

### 已驗證的結果（本機 Linux＋cargo xwin）

本機沒有 MSVC 的 `link.exe`，PE 是用 `cargo xwin`（rust-lld）驗的：「連兩次
建置逐位元組相同」只在本機的 rust-lld 上證明過。rust-lld 與 link.exe 的輸出
位元組不會相同，**不要**拿本機的 SHA 去比 CI 的 SHA。

兩個旗標的可移植性不對等：

- `/DEBUG:NONE` 有官方文件（[`/DEBUG`](https://learn.microsoft.com/cpp/build/reference/debug-generate-debug-info)，
  「The /DEBUG:NONE option doesn't generate a PDB」）。
- `/Brepro` 是微軟**未公開**的旗標：業界常用（Chromium、LLVM 文件、多個開放
  原始碼專案都這樣做），但沒有官方保證，也不是每一版 link.exe 都收。
- 本機只能證明 rust-lld 收這兩個旗標。**若 CI 的 link.exe 拒收 `/Brepro`
  （典型是 `LNK1117: invalid option` 或 unknown／unrecognized option），
  `build-windows` 會在連結階段直接紅**，不會靜默產出錯的產物；`build.ps1`
  遇到含 `LNK1117` 或 `/Brepro` 的失敗訊息會額外印一段提示。
- 出事時的處理：看 job log 的 linker 訊息，把 `.cargo/config.toml` 兩個
  windows-msvc target 的 `-C link-arg=/Brepro` 拿掉、保留 `/DEBUG:NONE`。
  可重現性會退回到「PE `TimeDateStamp` 會變」——同一 commit 重跑仍有幾 bytes
  差異（實測 12 bytes），其餘來源（PDB GUID、tar metadata）都已固定。

| 產物 | 第一次 SHA-256 | 第二次 SHA-256 | 結果 |
|---|---|---|---|
| `ht_tsf.dll`（x64，cargo xwin） | `1c7d256f1a8cbd4773ed5b9a46da23514655ebcd899a8a96a12c3ec64919efee` | 同左 | 相同 |
| `ht-engine.exe`（x64，cargo xwin） | `ba9462098c2dfb414ae8e0d8e2546f050a5764269559c2a9dce2f670db45920e` | 同左 | 相同 |
| `ht_tsf.dll`（x86，cargo xwin） | `cf066c68437eb7a1c6c45377d5e583de0b2c9bdad949e5c99a47ce4a303b6be2` | 同左 | 相同 |
| `hachitype-0.4.2-linux-x86_64.tar.gz` | `3832bd95da8843ed2706797fa8217961b0285ae66f876974f423cf48d505685f` | 同左 | 相同 |

x64 的驗證包含「清空 `target/x86_64-pc-windows-msvc` 後冷建置」，輸出與暖快取
的兩次建置相同。修改前同一組指令連兩次的 PE 差 12 bytes（PE 時間戳、debug
directory 的 `TimeDateStamp`、RSDS GUID 的低位），只加 `/Brepro` 時反而差
20 bytes（GUID 每次仍不同，`/Brepro` 把內容雜湊寫進時間戳與 REPRO 記錄，GUID
一變這些雜湊也跟著變），兩個旗標一起才歸零。Linux 的 tar.gz 在修改前整份壓縮
流都不同（deflate 狀態從第一個差異擴散），解開後的 tar 差 73 bytes。

### 前提與限制

- **建置目錄要一樣。** 原始碼的絕對路徑會編進 `ht-engine`／`ht-cli`（panic
  位置，例如 `<repo>/crates/ht-core`）；換一個 checkout 目錄建置，輸出就會不同。
  CI 的 runner 路徑固定（Linux `/home/runner/work/hachitype/hachitype`、
  Windows `D:\a\hachitype\hachitype`），重跑不受影響。要跨目錄重現得再加
  `--remap-path-prefix`，目前沒做。
- **本機用 mbx 建置的產物與 plain cargo 不一定相同。** 實測同一份原始碼、同一條
  `cargo build` 指令（三支出貨 bin 一起建），經 mbx（mise 的 rustc wrapper＋跨
  checkout 共用的編譯快取）與 `MBX_DISABLE=1` 建出來的 `ht-settings-ui` SHA-256
  不同（`f8fc1c64…` vs `0b8540…`），`ht-engine`／`ht-cli` 相同。共用快取可能回
  傳別的工作目錄建好的產物，而原始碼的絕對路徑會進二進位檔；CI 沒有 mbx，所以
  驗可重現性一律用 `scripts/check-repro.sh`——它設 `MBX_DISABLE=1`，與 CI 的
  plain cargo 對齊，也照 CI 的同一條 `-p … --bin …` 指令建置（cargo 的 feature
  聯集會隨選到的 package 改變，單獨 `-p ht-engine` 建出來的位元組就不一樣）。
- **簽章過的 setup.exe 不可能重現。** CI-2 之後 `build-windows` 一律不簽章
  （`installer/build.ps1` 沒有 `HT_SIGN_CERT`），`windows-setup-<version>`
  artifact 是可重現的；`sign-windows` 才用 signtool 加 Authenticode 簽章，
  RFC3161 時間戳記每次都不一樣。本機要驗「簽章後的重現性」時用 `-SkipSign`。
- **`SOURCE_DATE_EPOCH`**：`scripts/pack-release.sh` 與 `scripts/data-bundle.sh`
  都吃，預設 `0`（1970-01-01 UTC）。CI 沒另外設定，所以 tar 內所有檔案時間
  都是 0；要改成 tag 的 commit 時間就在呼叫前 `export SOURCE_DATE_EPOCH=$(git
  log -1 --format=%ct v<version>)`，同一版重跑仍會一樣。

### 驗證指令

```sh
scripts/check-repro.sh linux         # 三支 Linux bin 建兩次＋pack-release 兩次
scripts/check-repro.sh xwin          # x64 ht_tsf.dll／ht-engine.exe 建兩次（rust-lld）
```

兩支都會在兩次建置之間 `touch` 自家 crate 的 `.rs` 逼重編，最後印出 PASS 或
兩邊的 SHA-256。`build-windows` 不重跑 ISCC（Inno 本身不可重現，見
[`ci.md`](ci.md)），改成寫 payload 逐檔 SHA-256 清單，再與 x64／x86 artifact 的
`sha256sums.txt` 交叉核對；不一致才擋發版。CI-2 之後 `build-windows` 一律未簽章，
不需要再為簽章差異跳過這項檢查。

## Release 說明

`publish` 呼叫 `scripts/release-notes.sh` 產生並附上完整的 Release 說明，不再在
workflow 內 inline 拼字串：

```sh
scripts/release-notes.sh <版本> <iso版本> <true|false> <資料根目錄> <CHANGELOG 路徑>
```

- 版本與發佈日期（UTC）；版本有 pre-release 後綴時，另外註明 setup.exe 的
  `AppVersion` 是完整字串，`VersionInfoVersion` 只有四段數字
- 模型與資料版本：安裝包內 `manifest.json` 的 `version`（涵蓋詞典與模型）
- 資料包內容：bigram 語言模型是必要檔案、unigram 已退役、英文詞表與 zh-select
  神經選字模型都隨附；日文神經模型是 Jinen v2 small Q4_K_M（上游官方重量化，
  72,123,008 bytes）
- `docs/CHANGELOG.md` 中 `## <version>` 的段落
- 兩個平台的下載檔名與 `.sha256` 提示
- 簽章狀態：已簽章，或明確標「未簽章」與 SmartScreen／AppLocker 影響
- 已知限制：x64／x86 TIP 共用同一個輸入法項目、安裝程式需要管理員且只加進
  執行安裝的帳號、Linux 沒有桌面整合、設定變更後引擎 1 秒內熱重載（TSF 的快捷鍵
  表最多 5 秒或下次取得焦點）、Windows 實機流程仍需人工驗證

改說明內容或要確認資料檔齊全時，先跑檢查模式：

```sh
scripts/release-notes.sh --check <資料根>
```

`--check` 驗證說明引用的資料檔都存在，至少包含 `build-zh-bigram/lm.bin`、
`english/words.bin`、`models/zh-select/` 的 model／vocab／manifest 與 jinen 模型。
缺少時逐行印出 `::error::`、預期路徑，並以 exit 1 結束。

Release 已存在時只更新標題與說明，**不再用 `--clobber` 覆蓋 assets**（CI-7）：
只上傳還不在 Release 上的 asset，已存在的列出並略過，同名 asset 直接上傳會
失敗——要不要替換是人的決定。Release 標題就是 `<version>`，tag 是
`v<version>`。版本含 `-` 時一律建立成 pre-release，避免 RC 蓋掉 Latest 正式版。

## 發版步驟

1. 更新 `docs/CHANGELOG.md`，確認有 `## <version>` 段落。
2. 改 `Cargo.toml` 的 `[workspace.package] version`；必要時讓 `Cargo.lock` 跟著更新。
   RC 就寫 `0.1.0-rc.1`，`VersionInfoVersion` 會自動推出 `0.1.0.1`。
3. 用即將發佈的 bundle 跑嚴格模式全量，push/tag 前必須全綠：

   ```sh
   HT_REQUIRE_DATA=1 scripts/verify-data-bundle-tests.sh <bundle.tar.zst>
   ```

   這一步會解開 bundle、把 `HT_TESTDATA` 指到解開後的目錄，再跑
   `cargo nextest run --workspace --no-fail-fast`。缺資料或測試依賴未出貨的檔案
   會直接失敗，不會靜默 skip。
4. 跑 `cargo check --workspace --all-targets`，commit 到 `main` 並 push。等 main 的
   CI 測試通過；`publish` 的 needs 含測試，測試沒過就不會發版。
5. 在剛 push 的 commit 上建立 annotated 標籤，連同 commit 一起推上 main：

   ```sh
   git tag -a v0.1.0 -m release
   git push --follow-tags origin main
   ```

   `--follow-tags` 只推 annotated tag，所以必須用 `-a`。RC 版本帶 pre-release
   後綴，例如 `v0.1.0-rc.1`；`VersionInfoVersion` 是 `0.1.0.1`。

6. 到 Actions → CI 看 `check-tag`、三個測試、`build-windows`／`build-linux`、
   `install-smoke` 與 `publish`。build 與測試同時起步，`install-smoke` 等 setup.exe，
   `publish` 等全部成功。
7. 檢查 Release assets、說明與 checksum。`install-smoke` 已在乾淨 runner 跑過
   安裝與反安裝；Windows 實機仍建議再跑一次升級與反安裝。

手動試跑：Actions → CI → Run workflow。版本取自 `Cargo.toml`，只產 artifact
並跑安裝 smoke，不會建立 Release。另一個入口是 Actions → Release → Run
workflow，只產 artifact。

## 第一次發版要人工確認

release workflow 只能證明「建置與打包成功」，下面這些要在第一次 tag 前確認：

- [ ] `ci/data-bundle.env` 的 `URL=` 指向這次要發的 bundle，且資料包的產品資料只含
      `shipped: true` 的檔案（另含不列 manifest 的測試資料 `ht-testdata/`、
      `build-zh-bigram/manifest.json` 與 `ja-src/`，CI 靠它們跑資料測試）。
- [ ] 同一份檔案的 `SHA256=` 與 `scripts/build-data-bundle.sh`
      印出的 SHA-256 相同（64 位小寫十六進位）；`bash scripts/data-bundle-env.sh`
      讀得過，手動觸發時 log 印出的「資料包 SHA-256 通過」與它一致。
- [ ] push/tag 前用即將發佈的 bundle 跑 `HT_REQUIRE_DATA=1
      scripts/verify-data-bundle-tests.sh <bundle>`，全量測試必須全綠。
- [ ] `scripts/check-data-bundle.sh` 通過：bundle 不含 public-core，且 payload 的
      `data/` 只會是 manifest 的 13 個 `shipped: true` 檔案加 `data/manifest.json`。
- [ ] 資料包 `manifest.json` 包含 Jinen tokenizer
      （`models/quant/jinen-v2-xsmall/tokenizer.json`）。依 `docs/models.md`，這筆
      出貨前要補進 `ht-data` 的 catalog／manifest；沒列就不會進 setup.exe。
- [ ] 資料包 `english/` 同時含 `words.bin`、`manifest.json`、`NOTICE.txt`。
      `Dictionary::load_pack` 三者都要過大小與 SHA 檢查；少任一個就會退回原型
      詞彙，英文輸入查不到正式詞表。可用 `tar -tf <bundle> | grep '^english/'`
      確認三筆都在。
- [ ] `models/zh-select/model.q8_0.gguf`、`vocab.json`、`manifest.json` 與
      `models/manifest.json` 都在資料包與 setup.exe，catalog 標 `shipped: true`；
      原始 `model.onnx` 與 `models/zh-punct/` 不在（`zh-punct` 已於 2026-11-21
      從 catalog 移除）。
- [ ] `legal/licenses/MIT-Funmula.txt` 已隨 setup.exe 安裝，copyright 與授權全文保留。
- [ ] `LICENSE`、`NOTICE`、`legal/` 已打進 setup.exe（`installer-payload` 的缺口）。
- [ ] `legal/RUST-THIRD-PARTY-NOTICES.md` 與 `Cargo.lock` 一致：
      `python3 scripts/gen-rust-notices.py --check`（CI 的 `linux-lint` job 每次都跑）。
- [ ] `Cargo.toml` 版本符合 `x.y.z` 或 `x.y.z-<pre-release>`，`v<version>` 標籤
      與它完全一致；RC 的 `VersionInfoVersion` 是三段數字加 rc 序號
      （`0.1.0-rc.9` → `0.1.0.9`）。
- [ ] `docs/CHANGELOG.md` 有對應版本段落，內容沒有承諾未實作的功能。
- [ ] 要簽章的話，`SIGNING_PFX_BASE64`、`SIGNING_PFX_PASSWORD` 已設定，而且
      憑證沒有過期；不簽章則接受 Release 標「未簽章」。
- [ ] Windows 實機完成 `docs/install.md` 的「必須在 Windows 驗證」清單，至少
      確認安裝、`Win+Space`、打注音、升級與反安裝。
- [ ] 32 位元應用程式與 UWP 的行為符合已知限制，沒有被寫成支援。
- [ ] 在乾淨的 Linux 桌面環境開過 `ht-settings-ui`，必要共用函式庫都在。

## 本機可做的驗證

```sh
python3 -c "import yaml;[yaml.safe_load(open(p)) for p in ['.github/workflows/ci.yml','.github/workflows/release.yml']]"
bash -n scripts/build-data-bundle.sh
bash -n installer/validate-linux.sh
bash scripts/test-verify-bundle.sh              # Python 與 ht-cli 六情境比對
python3 scripts/verify-bundle.py <資料根>
cargo run -q -p ht-cli -- data verify <資料根>
HT_DATA_ROOT=<資料根> bash installer/validate-linux.sh
cargo build --release -p ht-engine -p ht-cli

# 版本推導乾跑：完整版本可含 pre-release，VersionInfoVersion 補上 rc 序號
python3 - <<'PY'
import re

for full in ("0.1.0", "0.1.0-rc.1", "0.1.0-rc.9"):
    assert re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?", full), full
    core, _, prerelease = full.partition("-")
    rc = 0 if not prerelease else int(re.fullmatch(r"rc\.(\d+)", prerelease).group(1))
    print(full, "-> VersionInfoVersion", f"{core}.{rc}")
PY
```

PowerShell 的版本推導與 ISCC 編譯只能在 Windows 驗；本機 Linux 最多做到上面這些。
`build.ps1` 的 `-IsoVersion` 若沒給，會自己從 `Cargo.toml` 推出四段版本；給三段時
會補上 rc 序號。

setup.exe 的完整建置、簽章與實機安裝只能在 Windows 做；`ci.yml` 的
`build-windows` 與 `install-smoke` 是第一個實際產出與安裝 setup.exe 的地方。
`release.yml` 的手動 job 也走同一支 `build.ps1`，產出一樣是 setup.exe。
