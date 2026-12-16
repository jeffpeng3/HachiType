# CI：job 版面、時間預算與取捨

`ci.yml` 是唯一入口；發版規則與標籤比對看 [`release.md`](release.md)。這一頁只講
**job 怎麼切、每一步為什麼存在、時間花在哪、還有哪些沒做**。版本基準是 0.4.2 的
run `48832513483`（attempt 1）與 0.4.1 的 `48649325411`；量測方法與逐 step 數字在
那次分析的原始紀錄裡，這裡只留會影響決策的部分。

## 版面

push main 時除 `check-tag` 之外全部同時起步；`build-windows-x64`／`build-windows-x86`
平行編譯，`build-windows` 收兩邊 artifact 做 Inno 打包，`sign-windows` 再簽章
（CI-2），`install-smoke` 等簽章後的 artifact，`publish` 再等全部（含 `linux-lint`）。

| Job | 做什麼 | 需要資料包 | `rust-cache` key |
|---|---|---|---|
| `check-tag` | 找 `v*` 標籤、比對 `Cargo.toml` 版本、輸出 `version`／`iso_version` | 否 | — |
| `linux-lint` | fmt（含 `installer/ht-tip-register`）、clippy、`cargo check --release --features dev`、Windows target 型別檢查、授權清單、品牌掃描、SBOM 產生檢查、`test-plan-test.sh`／`test-cache-prune.sh`／`test-verify-bundle.sh`／`test-data-bundle-env.sh` | 否 | `ci-linux-lint` |
| `security-audit` | `cargo audit`（RustSec advisory DB，只讀 `Cargo.lock`） | 否 | — |
| `linux (core) 1/2`／`2/2` | 解開資料包 → 全量 nextest（`--features dev --partition slice:N/2`）→ 掃 log 驗真實資料測試 → golden／doctest／partition 覆蓋驗證（只在 1/2） | 是 | `ci-linux`（只 1/2 存檔） |
| `linux-tarball-smoke`（PR） | PR 上建三支出貨 bin → `pack-release.sh` → `smoke-linux-tarball.sh`（CI-4） | 否 | `release-linux`（只還原） |
| `windows-msvc-1`／`2` | 同 `linux` 的 nextest 切半（Windows target），1/2 另跑 Doctest 與覆蓋驗證 | 是 | `ci-windows` |
| `test-windows` | 沒有資料包時仍編得過、跑得動：`cargo test --workspace`、Windows 專屬 clippy、i686 型別檢查、installer 獨立 workspace（fmt／clippy／test） | 否 | `test-windows` |
| `build-windows-x64` | 只編譯 x64 五支 exe、x64 `ht_tsf.dll` 與 `ht-tip-register`，上傳 `target/installer-input/x64` | 否 | `release-windows-x64` |
| `build-windows-x86` | 只編譯 i686 `ht_tsf.dll`，上傳 `target/installer-input/x86` | 否 | `release-windows-x86` |
| `build-windows`（打包） | 下載兩邊 artifact → 組 payload、Inno（不簽章）→ `windows-setup-<version>` | 是 | — |
| `sign-windows` | 吃 `windows-setup-<version>`，有 secret 才寫 PFX、簽章、`signtool verify`，`finally` 刪 PFX；輸出 `windows-signed-<version>` 與 `signed`／`signing_requested` | 否 | — |
| `build-linux` | 出貨 tar.gz → `smoke-linux-tarball.sh`（CI-6） | 否 | `release-linux` |
| `install-smoke` | 安裝 `windows-signed-<version>`、doctor、反安裝；`needs: [check-tag, build-windows, sign-windows]` | — | — |
| `cache-prune` | main push 收尾清理舊快取；`needs: [linux, build-linux]`、`if: always()` | — | — |
| `publish` | `needs: [check-tag, linux, linux-lint, security-audit, windows-msvc-1, windows-msvc-2, test-windows, build-windows, sign-windows, build-linux, install-smoke]`；先跑 `scripts/signing-policy.sh`（CI-1：沒有 secret 可發未簽章版、有 secret 但沒簽成則拒絕）；產生 SBOM、上傳 assets（CI-7，不再 `--clobber`） | — | — |

`linux` 是矩陣 job（`matrix.slice: [1, 2]`），`needs: linux` 的 `test-compat` 會等
兩個 slice 都完成。`test-compat` 只在 `schedule`／`workflow_dispatch` 跑。

另外 `.github/workflows/codeql.yml` 每週與 PR 掃 workflow（actions 語言）；
`.github/workflows/cache-prune.yml` 是每日排程的清理備援。

## 資料包設定（`ci/data-bundle.env`）

資料包 URL 與 SHA-256 寫在 repo 內的 `ci/data-bundle.env`（`URL=`、`SHA256=`），
workflow **不讀 repo variables**。需要資料包的 job（`linux`、`test-compat`、
`windows-msvc-1／2`、`build-windows`）在 checkout 後都有一樣的一步：

```sh
bash scripts/data-bundle-env.sh >> "${GITHUB_OUTPUT}"
```

它輸出 `url=` 與 `sha256=`（小寫 64 位十六進位），後面的 `actions/cache` key 用
`hachitype-data-${{ runner.os }}-${{ steps.data-env.outputs.sha256 }}`，下載步驟的
`DATA_BUNDLE_URL`／`DATA_BUNDLE_SHA256` 也由這裡給。缺檔、缺鍵、空值、未知的鍵或
SHA 不是 64 位十六進位，都在這一步 `::error::` 失敗；沒有「跳過雜湊檢查」的路徑，
也不會退回沒有資料的降級環境。`release.yml` 的 `workflow_dispatch` 輸入
`data_bundle_url`／`data_bundle_sha256` 只是覆寫（不給就用檔案值），檔案本身仍要
存在且合法。`test-windows`、`build-windows-x64`／`x86` 不讀資料包，沒有這一步。

換資料包的步驟見 [`release.md`](release.md)；檔案的格式與驗證規則在
`scripts/data-bundle-env.sh`，案例測試是 `scripts/test-data-bundle-env.sh`
（`linux-lint` 會跑，順便驗 workflow 沒有回去讀 `vars`）。

## CI hardening（CI-2／3／4／6／7／8、EVAL-6）

### CI-3：所有 cargo 呼叫都帶 `--locked`

workflow 內的 `cargo build`／`check`／`clippy`／`nextest`／`test`／`run` 全部加
`--locked`（`ci.yml` 17 處、`release.yml` 1 處），避免 runner 上的 cargo 自行更新
`Cargo.lock` 而掩蓋 lockfile 與 `Cargo.toml` 不一致。`cargo fmt` 不吃 `--locked`，
維持原樣。走腳本的呼叫也已經帶：`scripts/check.sh`（`clippy --locked`）、
`scripts/verify-data-bundle-tests.sh`（`nextest run --locked`）、
`scripts/test-verify-bundle.sh`（`cargo run --locked`）、`installer/build.ps1`
（三組 cargo 參數都含 `--locked`）。

### CI-2：action 全部 pin 到 commit SHA、簽章獨立成 job

`.github/workflows/*.yml` 的 62 個 `uses:`（ci.yml 52、release.yml 9、
cache-prune.yml 1）全部改成 `@<40 位 SHA>` 並在行尾註解原本的 tag。SHA 用
`git ls-remote` 解：annotated tag 取 `^{}`（`Swatinem/rust-cache` v2 →
`d1527c8f…`、`github/codeql-action` v3 → `bd1677e6…`），lightweight tag 直接用
（`actions/checkout` v5 → `fbc6f399…`）。`dtolnay/rust-toolchain` 沒有可對應的
版本化 ref，pin 在 `master` 當下的 commit `d915a31d…`，`toolchain: 1.100.0`
不變。

簽章從 `build-windows` 拆到 `sign-windows`（吃 artifact、輸出 `signed`）；PFX
只在這一個 job 的單一 step 內存在，`finally` 用 `Remove-Item` 刪掉，並從
`CurrentUser\My` 移除憑證。取捨：`build.ps1 -Stage Package` 不再收到
`HT_SIGN_CERT`，**payload 內的 exe／dll 不再逐檔簽章**，Authenticode 只覆蓋
`setup.exe`。要回復「解開安裝包後每個檔都有簽章」就必須把 PFX 放回
`build-windows`，與最小權限衝突；目前接受範圍縮小，並在 `sign-windows` job
註解與這裡記錄。

### 相依更新（2026-12-16，dependabot PR 重套在目前 main）

dependabot 的 PR 分支 base 是舊 main，直接合會把舊 base 帶回來；改在目前 main 上
重套同樣的版本變更，action 維持 SHA pin：

| action | 舊 | 新 |
|---|---|---|
| `actions/checkout` | v5 `fbc6f399…` | v7.0.1 `3d3c42e5…` |
| `actions/cache/{restore,save}` | v5 `caa29612…` | v6.1.0 `55cc8345…` |
| `actions/download-artifact` | v7 `37930b1c…` | v8.0.2 `9000827c…` |
| `github/codeql-action/{init,analyze}` | v3 `bd1677e6…` | v4.39.7 `536ab0cf…` |

`github/codeql-action` 的 init 與 analyze 必須同版本：只升 init 的 PR 會讓 CodeQL
job 直接 configuration error（analyze 會比對 init 寫下的版本）。v4.39.7 是 v4 線
含 GHSA-r4rr-x8p7-qv2x 修正的版本。

### CI-6／CI-4：Linux tarball smoke（tag 與 PR 各一處）

`build-linux` 在 `pack-release.sh` 之後、上傳 artifact 之前跑
`scripts/smoke-linux-tarball.sh`（必要檔案、`ldd` 無 `not found`、
`--version`），壞的 tarball 不會傳給 `publish`。

PR 過去不驗出貨產物，新增 `linux-tarball-smoke`：`if: pull_request`，建同三支出貨
bin → `pack-release.sh` → `smoke-linux-tarball.sh`，不上傳 artifact，快取只還原
`release-linux`。

**BLOCKED（installer 在 PR）**：在 PR 編譯 Inno 安裝器（ISCC，未簽章）需要
Windows runner（約 10 分鐘 build＋1 分鐘 ISCC），與 `install-smoke` 的驗證面
重疊，且無法在 Linux 驗；先只加 Linux tarball smoke。要做時的形式是
`installer/build.ps1 -Stage All -SkipSign`（不帶 `HT_SIGN_CERT`，不需要 secret），
放在 Windows runner 的 PR job。

### CI-7：SBOM 與禁止 clobber

- `publish` 產生 `dist/sbom-<version>.spdx.json`（`scripts/gen-sbom.py`，讀
  `Cargo.lock`，SPDX 2.3，授權欄位 `NOASSERTION`），與 exe／tar.gz 一起上傳。
  `linux-lint` 另跑一次腳本本體檢查，避免發版當天才壞。
- `gh release upload … --clobber` 已移除。Release 已存在時只更新說明；asset
  只上傳還不在 release 上的，存在的列出並略過——同名 asset 直接上傳會失敗，
  這是刻意的，手動替換才算覆蓋。
- **BLOCKED（執行期 attestation）**：`actions/attest-build-provenance` 需要
  `id-token: write`／`attestations: write` 權限，且目前只支援 public repo 上的
  建置；repo variables 與 visibility 未確認，加了會讓 publish 在沒啟用的 repo
  上紅。替代方案：確認 repo 是 public 後在 `publish` 加
  `actions/attest-build-provenance@v2`（依同樣規則 pin SHA）的 step 與上述權限。
  SBOM 已涵蓋套件清單與 checksum。

### CI-8：衛生

- `security-audit` job（`cargo audit`）。上線前先修掉 4 個 vulnerability：
  `serde_json` 1.0.154 → 1.0.157、`url` 2.5.8 → 2.5.9、連帶
  `form_urlencoded` 1.2.2 → 1.2.3（lockfile 與
  `legal/RUST-THIRD-PARTY-NOTICES.md` 一起更新；`cargo audit` 現在 0 個
  vulnerability、13 個 unmaintained／yanked warning，exit 0）。
- `.github/workflows/codeql.yml`（每週＋PR，actions 語言）。**BLOCKED**：Rust 的
  CodeQL 仍是 public preview，需要 build-mode 與另一輪編譯，成本不划算。
- `linux`／`linux-lint`／`build-linux` 的 `actions: write` 改 `read`；刪快取的
  步驟集中到 `cache-prune` job（唯一有 `actions: write` 的 job）。
- 所有 `actions/checkout` 加 `persist-credentials: false`（17 處，含
  `release.yml`／`cache-prune.yml`）。
- `ht-tip-register` 補 fmt（linux-lint 與 test-windows）與 clippy
  （test-windows）；`installer/ht-tip-register/src/platform.rs` 一併套 rustfmt。
- `scripts/test-plan-test.sh`、`test-cache-prune.sh`、`test-verify-bundle.sh`
  接進 `linux-lint`。三支本機都通過（`test-verify-bundle` 6/6 情境）。

### EVAL-6：release profile 延遲測試 job（BLOCKED）

沒有把「release profile 跑延遲／預算測試」接進 CI，原因與替代方案：

- 成本：`--release` 會重建整個 workspace（4 核 runner 約 10～15 分鐘），延遲
  測試還要下載並解開約 1 GB 資料包；加上既有的 nextest 已是 21 分鐘，等於讓
  關鍵路徑翻倍。
- 目前的延遲斷言多數已改成量 CPU time（`ht_testdata::cpu`，見
  `docs/port/testing.md`），debug 與 release 的差距主要在 IO 與預熱，release
  專屬的訊號只有 `ht-engine` 的 prewarm（門檻寬，5s／500ms）。
- 替代方案（未實作、不假裝）：夜間或手動 workflow `eval-latency.yml`
  （`workflow_dispatch`＋`schedule`），在 `ubuntu-24.04` 上
  `cargo nextest run --release --locked -p ht-engine` 加資料包快取；先用
  `workflow_dispatch` 跑三次看變異，再決定是否開排程。手動指令：
  `HT_TESTDATA=<資料根> cargo nextest run --release --locked -p ht-engine`。

## 時間花在哪（0.4.2 的 linux job，41m20s）

| Step | 耗時 | 佔比 |
|---|---:|---:|
| 全量 nextest（2609 支，測試本體 1213.8s） | 21m45 | 52.6% |
| Dev 工具建置（`cargo build --release --workspace --features dev`，346 個 crate 重編） | 10m21 | 25.1% |
| 真實資料測試重跑（119 支，222.1s） | 3m45 | 9.0% |
| Dev 工具測試（`-p ht-cli --features dev`，103 支） | 1m49 | 4.4% |
| rust-cache 還原／存檔 | 58s／55s | 4.4% |
| 其餘（fmt、clippy、型別檢查、notices、brand、golden、doctest、清空快取） | 46s | 1.9% |

三件事因此成立：

1. **沒有跑兩輪全量。** 全量只有第 19 步那一輪；重複的是第 20 步的 119 支
   （222 秒），第 17 步的 `-p ht-cli --features dev` 則是**不是子集**的另一批
   （`--features dev` 才有的 31 支，含會 spawn `ja-eval` 的 `eval_ja_parity`）。
2. **release profile 的 dev 建置沒有消費者。** 那 10 分 21 秒的產物後面沒有任何
   步驟會用；`build-windows`／`build-linux` 是獨立 job、獨立 target、不帶 feature。
3. **測試已經把 4 核算滿。** 2609 支的 CPU 時間合計 4833 秒，牆鐘 1213.8 秒，
   平均平行度 3.98／4。調 `-j`、拆單支測試都沒有用，只能換更大的 runner 或多
   runner 切半。

## 為什麼這樣切

### `build-windows` 拆成 x64／x86／打包三段

原本一個 job 的 21m06 停在 `install-smoke` 前面：`rust-cache` 還原 59 秒、資料包
下載 113 秒、x64 編譯 9m54、x86 編譯 2m49、payload 與 Inno 約 1 分鐘、最後
`rust-cache` 存檔 183 秒。x64 與 x86 其實互不相依，資料包也只有最後的 payload
需要；拆開後：

- `build-windows-x64`：只跑 `installer/build.ps1 -Stage X64`，產物含五支 exe、
  x64 `ht_tsf.dll` 與 `ht-tip-register.exe`，複製到
  `target/installer-input/x64` 後上傳。這個 job 不碰資料包，也不需要 Inno。
- `build-windows-x86`：只跑 `-Stage X86`，產物是 i686 `ht_tsf.dll`，上傳到
  `target/installer-input/x86`。與 x64 平行。
- `build-windows`：沿用原名稱，`needs: [check-tag, build-windows-x64,
  build-windows-x86]`；下載兩邊 artifact、還原資料包、跑 `-Stage Package` 組
  payload 與 ISCC（CI-2 之後不再簽章；簽章是 `sign-windows`）。`install-smoke`
  與 `publish` 的 `needs` 不必改名。

`-Stage X64`／`X86` 只信任本次 `cargo build`，會在 job 內用 mtime 擋掉 rust-cache
還原的舊檔，並把 SHA-256 清單寫進 `sha256sums.txt`；`-Stage Package` 跨 job
不比較 mtime，改驗那份清單。不給 `-Stage` 時預設 `All`，行為與拆分前的一條龍
完全相同，本機與 `release.yml` 照舊。

預期關鍵路徑約 14 分鐘：x64 9m54＋存檔 183 秒＋打包約 1m ≈ 13m57；
x86 與 x64 平行，不再另加。實際秒數要等下一次 Windows CI run 才會有真數字。

### 可重現性檢查：比 payload，不比 setup.exe

**ISCC 本身不可重現。** v0.4.4 實測：同一份 payload 連編兩次，`setup.exe` 的
SHA-256 不同、大小相同（未簽章），差異來自 Inno 的封裝（uninstaller／檔頭帶
編譯時間）。所以 CI 不再「第二次編譯 setup.exe 再比 SHA」，改成驗兩件能驗的事：

1. **payload 可重現**：`Get-ChildItem -Recurse` 逐檔算 SHA-256，排序後寫進
   `target/installer/payload-sha256.txt`。payload 內的 exe／dll 已由 `/Brepro` 與
   `/DEBUG:NONE` 固定位元組（見 `.cargo/config.toml`），這份清單是可重現的。
   在**同一份** payload 上再產生一次清單只是恆等，意義不大，所以不做第二次對照。
2. **payload 與 x64／x86 artifact 一致**：拿 `target/installer-input/{x64,x86}/
   sha256sums.txt` 交叉核對，清單裡的每個檔案都必須在 payload 以相同 SHA-256
   出現。這才是真正的「來源一致性」。payload 內的資料檔與授權文件不在 artifact
   清單，略過。

不一致才 `throw`；這與舊的第二次編譯檢查相同，只有這一條會擋發版。`signed=true`
時跳過：簽章會在 ISCC 前直接改寫 payload 內的 exe／dll，簽章後位元組一定與
artifact 清單不同，不能把簽章差異誤判成來源不一致。檢查失敗不影響 `publish` 的
其他邏輯——它只在 `build-windows` 這一個 job 內紅。

### `linux-lint`：不需要資料包的驗證不要排在測試前面

fmt、clippy、dev feature 型別檢查、Windows target 型別檢查、授權清單、品牌掃描
都不讀資料包，也不產生測試 profile 的產物。它們在 0.4.2 佔了 12 分 03 秒
（其中 dev 建置 10 分 21 秒），全部序列排在 21 分鐘的測試前面。拆成獨立 job 後
`linux` 的牆鐘只剩測試本身，這台 runner 與測試平行跑。

`linux-lint` 用**自己的** `ci-linux-lint` 快取 key，不與測試 job 共用：這裡產的是
clippy（meta profile）與 release dev 產物，`linux` 產的是 test profile 產物；
共用一個 key 時兩邊互相覆蓋，每次都得重編。代價是多一台 runner 與一個 2～3 GB
的 key（配額見下節）。

dev-only bin 也要過 clippy（`--features dev`）：一般 workspace clippy 看不到
`required-features = ["dev"]` 的 bin，`cargo check --release --features dev` 又只驗
型別。`linux-lint` 在既有 clippy 之後再跑
`scripts/check.sh --workspace --all-targets --features dev -- -D warnings`。

### 全量只跑一輪：`--features dev` 併入、真實資料測試改掃 log

- 測試步驟改成 `verify-data-bundle-tests.sh "${HT_IMEDATA}" --features dev`，
  刪掉獨立的 `-p ht-cli --features dev`。本機 `cargo nextest list` 實測
  2609 → 2640 支，省下另一輪 103 支（109 秒）與對應的 test binary 編譯。
- `verify-data-bundle-tests.sh` 在設了 `NEXTEST_LOG` 時用
  `cargo nextest run … --color never 2>&1 | tee "${NEXTEST_LOG}"`，把人類可讀輸出
  留一份。
- `check-real-data-tests.sh --from-log <log>` 不再自己跑一輪，只掃那份輸出
  （見下節的契約），省下 119 支的重跑（222 秒）。

`--features dev` 讓 workspace 的 Summary 由 2609 變 2640，這是預期差異。

### `linux` 測試切 `slice:1/2`／`2/2`

測試的 CPU 時間已吃滿 4 核，只有多 runner 能再縮。切法與 `windows-msvc` 相同：
`--partition slice:N/2`，`slice` 對所有 binary 一起 round-robin，慢測試會分散到
兩邊（`count` 會在 binary 個數為奇數時偏一邊，`hash` 有機會把幾條慢的湊在一起，
比較見〈Windows 測試拆分〉）。

拆完最容易犯的錯是「漏掉一批」或「兩邊都跑同一批」，所以 1/2 多跑一步覆蓋驗證：
用 `cargo nextest list` 列三份（完整、`slice:1/2`、`slice:2/2`），以
`sort`＋`comm` 斷言「兩邊相加等於完整清單」「交集為空」「沒有測試不屬於任何
一邊」。doctest、注音 golden、資料包存檔、舊快取清理都只在 1/2 跑；2/2 不存
`ci-linux` 快取（兩邊同時上傳同一份 2～3 GB 的 target，另一邊一定輸，白花時間）。

風險與代價：多一台 runner；兩邊各編一次 test binary（+91 秒）；partition 用索引
切，慢測試若剛好集中在一邊會有 10～15% 不平衡（Windows 實測 551.7 對 624.5 秒）。

### dev 工具建置改成 `cargo check --release`（不是 build）

原本是 `cargo build --release --workspace --features dev`。那一步的價值只有一個：
**「release profile 帶 `dev` feature 時仍能編」**。它不連結出貨物、不上傳、不打包，
產物沒有任何後續消費者（`build-windows-x64`／`build-windows-x86`／`build-linux`
是獨立 job、獨立 target、不帶 feature）。真正跑起來由同一輪 nextest 的
`--features dev` 覆蓋——那是 debug
profile 的執行檔，`eval_ja_parity` 會 spawn `ja-eval` 子行程。

改成 `cargo check --release --workspace --features dev` 後，省下的是**連結**：
本機 20 核 aarch64、冷 target 實測 build 80.5 秒／1361 CPU 秒、check 24 秒／
209 CPU 秒（約 1/6.5），換算 4 核 runner 由 620 秒降到約 95 秒。

**不再驗的是什麼**：dev bin 在 release profile 下的 thin LTO 連結與 `strip`。
風險評估：

- dev bin 不進任何出貨物：`required-features = ["dev"]` 擋住預設建置，
  `crates/ht-cli/tests/bin_features.rs` 用 `cargo metadata` 鎖住這份分界，
  `installer/build.ps1` 的 `$shippedBins` 是安裝包白名單。
- 出貨物的 release 連結仍由 `build-windows-x64`／`build-windows-x86` 與 `build-linux` 驗，
  那才是使用者拿到的檔案。
- 殘留風險：只會在「dev feature＋release＋LTO」下才現形的連結錯誤（例如
  link-time symbol 或 LTO 相關的 duplicate definition）要等有人真的
  `cargo build --release --workspace --features dev` 才會發現。要補驗就在本機
  跑那一行；這一步不適合放回 CI 的關鍵路徑。

這條規則與 0.4.2 的時間暴增是同一件事：`ht-tsf-dll`（純 cdylib）讓 release
profile 的相依全部吃到 `-C linker-plugin-lto`，metadata hash 一變就是 346 個
crate 重編（本機重現 361 個 crate、75 秒）。`check` 走 meta profile、沒有 LTO，
所以不受影響。

## `--from-log` 的契約

`verify-data-bundle-tests.sh` 與 `check-real-data-tests.sh` 之間有兩件事約定：

1. **輸出格式**：`cargo nextest run --color never`，stdout＋stderr 同一份。每一條
   測試會有一行 `PASS [ 1.2s] ( 34/1320) <binary-id> <test-name>`（失敗狀態
   `FAIL`／`TIMEOUT`／`ABORT`／`SIGSEGV` 同格式，`LEAK` 也同格式）。腳本會先
   剝掉 ANSI；重試的行（`TRY 2 PASS [...]`）也認得。
2. **參數必須與 Test 步一字不差**：`check-real-data-tests.sh` 收的
   `--features dev --partition slice:N/2` 要與
   `verify-data-bundle-tests.sh` 那一輪完全相同。期望集合是
   `真實資料測試（-E binary(/_data/) + binary(/real_)）` ∩ `本輪範圍`，而
   `本輪範圍` 是拿**同一組參數**去列**不帶 `-E`** 的 `nextest list`。

第 2 點的兩個坑都是實際踩過的：

- **不能把 `--partition` 交給帶 `-E` 的 list。** nextest 的 `slice` partition 是
  對「這次篩選之後的集合」再切：測試步驟沒有 `-E`（它跑全量），帶 `-E` 的 list
  切的是 119 支那份子集，兩邊選到的不是同一批。
- **不能漏掉 `--features dev`。** 測試步驟的集合是 2640 支（帶 dev），只列
  2609 支會讓 slice 的索引整體偏移；實測真的跑 `slice:1/2` 與 `slice:2/2`
  （各 1320 支），漏了 dev 的那份清單 59 條**全部**變成「沒執行證據」、兩邊都紅。

`nextest list` 與 `nextest run` 在同一組參數下選到的測試相同
（`-p ht-data --partition slice:1/2` 實測 list 50 對 run 50，逐條一致），所以
「拿同一組參數列一次」是可靠的。

**只驗證「有執行且成功」，不防偽造。** 期望的每一條都必須留下 `PASS` 行：
`FAIL`／`TIMEOUT`／`ABORT`／`SIGSEGV` 會指名是哪一條、判紅；`LEAK` 視為已通過
（nextest 預設不因此失敗），但印 `::warning::`。清單為 0、log 空的、少任何一條
證據也都紅；nextest 改人類輸出格式時同樣紅（不會默默通過），那時改
`check-real-data-tests.sh` 的 regex 即可。有人手動把幾百行 `PASS` 貼進 log 這種
情況擋不了，也不在守門範圍內——它防的是「測試被過濾掉／跳過」與「測試失敗了卻
沒人看」，不是防造假。

不想用 `--from-log` 時（本機）就是原本的行為：自己跑 `-E` 那 119 支，`list` 與
`run` 都帶同一組參數。

## 快取與配額

| Workflow | Job | shared-key | `cache-all-crates` |
|---|---|---|---|
| `ci.yml` | `linux-lint` | `ci-linux-lint` | `true` |
| `ci.yml` | `linux`（1/2、2/2） | `ci-linux` | `true` |
| `ci.yml` | `windows-msvc-1`／`2` | `ci-windows` | `true` |
| `ci.yml` | `test-windows` | `test-windows` | `true` |
| `ci.yml` | `build-linux` | `release-linux` | `false` |
| `ci.yml` | `linux-tarball-smoke`（PR） | `release-linux` | `false` |
| `ci.yml` | `build-windows-x64` | `release-windows-x64` | `false` |
| `ci.yml` | `build-windows-x86` | `release-windows-x86` | `false` |

repo 上限 10 GB，每個 job 的快取 1～3 GB。拆分前 0.4.2 每個 job 都換 key，收尾上傳
合計 535 秒 runner 時間（linux 55s、windows 1/2 119s、test-windows 178s、
build-windows 183s；最後那 183 秒卡在 `install-smoke` 前面）。拆分後 x64／x86
各有自己的 key，不再把兩個 target 目錄塞進同一份 `release-windows`。兩邊各自
存檔：x86 的存檔與 x64 編譯重疊，不額外增加關鍵路徑；x64 的存檔仍排在打包之前，
是預估時間裡最大的固定成本。資料包快取仍由打包 job 負責存。
接近上限時先關 `ci-windows` 的 `cache-all-crates`，再不夠才動 `ci-linux`；
`linux-lint` 是最新的一份，也是唯一產 release dev／clippy 產物的 job。

## 本機驗證

```sh
python3 -c "import yaml;yaml.safe_load(open('.github/workflows/ci.yml'))"
bash -n scripts/verify-data-bundle-tests.sh scripts/check-real-data-tests.sh
bash scripts/test-data-bundle-env.sh
actionlint .github/workflows/*.yml
pwsh -NoProfile -Command '$e=$null; [void][System.Management.Automation.Language.Parser]::ParseFile((Resolve-Path installer/build.ps1), [ref]$null, [ref]$e); if ($e) { $e; exit 1 }'
```

`actionlint` 現在 **0 個警告**（`check-tag` 的 `SC2129` 已改成單一 block
redirect；出現任何警告就是這次改壞了）。Windows 的實際編譯、ISCC、簽章與
安裝只能在 CI 或 Windows 本機驗；Linux 能驗的是 YAML、actionlint、
`installer/validate-linux.sh` 與 PowerShell parser。

`--from-log` 的正反例（`HT_TESTDATA` 指到資料根目錄、`HT_REQUIRE_DATA=1`）。
**參數要與 Test 步一字不差**，下面是 `--features dev`＋partition 的形狀：

```sh
# 產生一份真的跑過 119 支的輸出（本機版；CI 是全 workspace）
cargo nextest run --workspace --no-fail-fast --color never \
    -E 'binary(/_data/) + binary(/real_/)' > /tmp/probe.log 2>&1

bash scripts/check-real-data-tests.sh --from-log /tmp/probe.log          # 119/119，exit 0
: > /tmp/empty.log
bash scripts/check-real-data-tests.sh --from-log /tmp/empty.log          # exit 1
```

真的要驗 slice 就要連 `--features dev` 一起跑（未帶 dev 會讓 slice 索引錯位，
兩邊都紅）：

```sh
for s in 1 2; do
  cargo nextest run --workspace --no-fail-fast --color never --features dev \
      --partition slice:$s/2 2>&1 | tee /tmp/slice$s.log
  bash scripts/check-real-data-tests.sh --from-log /tmp/slice$s.log \
      --features dev --partition slice:$s/2
done
# 2026-12-12 本機實測（1320＋1320＝2640 支）：
#   slice:1/2 → 清單 60 條、60 條 PASS，exit 0
#   slice:2/2 → 清單 59 條、59 條 PASS，exit 0（60＋59＝119）
```

刪掉輸出裡的任一條 `PASS` 行、或把一條改成 `FAIL`，都會指名該測試並 exit 1；
把 `slice:1/2` 的 log 交給 `slice:2/2` 也會紅。

## 還沒做的選項

以下都**沒有**實作，數字是估算，留給下一次觀察後再決定。

| 選項 | 內容 | 預期 | 風險 |
|---|---|---|---|
| `test-windows` 去掉全量 `cargo test` | Windows 的 nextest 已由 `windows-msvc-1/2` 跑完；保留 Windows 專屬 clippy、i686、installer | 省 Windows runner 4 分鐘，不影響總時長 | 失去「沒有資料包仍跑得動」的獨立訊號，可改成只跑 Windows 專屬 crate |
| sccache | 放在 `build-windows`／`linux-lint` | 日常 PR 有幫助 | 旗標變動時仍全 miss，不能取代 `cargo check` |
| 8 核 larger runner | 測試牆鐘約 1214/2 ≈ 610s | 與 partition 相同效果、沒有不平衡 | 公開 repo 也計費，約 $0.32／次 |
| 最慢的測試 | Top-10 合計 733s（15.2%），單支最慢 130.2s 是 engine 子行程載資料 | 收益有限（4 核已滿） | 要共用 engine 測試的資料載入，風險高 |

## 量測來源與誤差

- job／step 起訖：`gh api repos/.../actions/runs/48832513483/attempts/1/jobs` 與
  `.../actions/jobs/<id>`（該 run 有 3 次 attempt，直接用 run 的 jobs 會拿到
  attempt 3 的 `started_at`）；0.4.1 對照是 `48649325411`。
- 本機量測：GB10（aarch64、20 核），`MBX_DISABLE=1` 走真 cargo，
  `CARGO_TARGET_DIR` 指到本機的 `<建置根>/targets/*`（外部參照）。
- 誤差：兩次 run 的機器不同，跨 run 比較有 ±20% 雜訊（同一批 6 ms 的小測試都差
  1.5 倍）。本文的差值都用同一 run 內的 step 佐證；`+7m23` 有一部分是機器與 IO
  競爭，不全是程式變慢。patch 的實際秒數是推算，沒有真的跑 GitHub CI。
