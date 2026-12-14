# Agent 操作注意事項（HachiType）

全域 `team` plugin 提供 orchestrator、task、checker、merger 四個 agent 與 `team.*` 工具。角色行為寫在各自的 system prompt；這份只放 ht 專屬參數與限制。

## Team 設定

```yaml
team:
  repo: hachitype
  base: main
  worktree_root: wt
  report_dir: /tmp/opencode
  branch: "task/{name}"
  brief: "{report_dir}/task-{name}.md"
  result: "{report_dir}/{name}-result.md"
  gate:
    - cargo nextest run --workspace
    - cargo test --workspace --doc
    - installer/validate-linux.sh
    - python3 scripts/gen-rust-notices.py --check
  lint:
    - cargo fmt --all -- --check
    - scripts/check.sh --workspace --all-targets -- -D warnings
    - scripts/check.sh --workspace --all-targets --features dev -- -D warnings
    - python3 scripts/check-brand.py
  release:
    - Cargo.toml 版本 +1，Cargo.lock 更新
    - docs/CHANGELOG.md 最前面加版本段落（`## <version>`；release 說明腳本抓這一段）
    - 一個 release commit
    - cargo check --workspace 與 gen-rust-notices.py --check
    - annotated tag `v<version>`（與 Cargo.toml 版本一致；ci.yml 的 check-tag 會核對）
    - git push origin main --follow-tags
    - 發版流程在 ci.yml（release.yml 只供 workflow_dispatch 手動測建置）：
      gh run watch <id> --exit-status，9 個 job 全 success（check-tag、linux、
      windows-msvc-1、windows-msvc-2、test-windows、build-windows、install-smoke、
      build-linux、publish）
    - 回報兩者的 SHA-256：
      - release assets：hachitype-<v>-x64-setup.exe 與
        hachitype-<v>-linux-x86_64.tar.gz（publish 已同步發布對應的 .sha256）
      - 解開 setup 後的 ht-tsf.dll、ht-engine.exe：使用者實機 smoke 是對
        安裝目錄裡的檔案，不是只看安裝包；用 innoextract 解開後計算，
        解不開就用 install-smoke job 的 doctor 輸出並註明來源
```

- `team:` 的相對路徑以這份 `AGENTS.md` 的上一層目錄（orchestrator 的工作目錄）為基準；checker 段以 repo 為基準。
- todo 檔是 orchestrator 工作目錄的 `team-todo.md`，不在 repo 內，不要 commit。
- task 完成一律呼叫 `team.done({ path })`；沒呼叫就不算完成。
- task 判斷無法執行時，把目前狀態、原因、建議寫進 result，第一行 `status: cannot`，呼叫 `team.done({ path, status: "cannot" })`；orchestrator 標 `blocked`，不交 checker。
- 沒有 base 依賴的 task 同一輪一起派出，平行跑；依賴前一條分支的等它完成再建。
- 查目前狀態用 `team.status`，看 agent 最新回覆用 `team.output`。
- 要指定模型就在 `team.task`／`team.tab`／`team.spawn` 加 `model: provider/model#variant`；不給就用預設。
- 收尾用 `team.cleanup`。
- 路徑預設用絕對路徑；`team:` 的相對路徑原樣傳給 `team.*`，由工具以 orchestrator 的工作目錄解析。

## 環境

- 使用 mise 管理 js 與 go（版本由專案 `mise.toml` 或全域 `~/.config/mise/config.toml` 決定）。
- 使用 uv 執行 python；沒有環境時用 `uv init . --bare`。
- 非互動 shell（腳本、CI、cron）用 `mise exec -- <cmd>`，不要假設 node／go 在 PATH。
- 目前是 128GB UMA 的 GB10。
- `cargo`、`cargo nextest`、`mbx` 都直接在 PATH 上，不需要 `mise exec --`。rust 由 rustup 管理，`rust-toolchain.toml` 釘版本；nextest 與 mbx 是 mise 的 shim。

## 給使用者的 Windows 指令一律加 `-Encoding UTF8`

實機回報與 log 都是繁中，PowerShell 5.1 預設用 ANSI（cp950）讀寫，會把 UTF-8 的 log 讀成亂碼，或把輸出寫成 cp950 讓我看不到中文。

- `Get-Content` 一律帶 `-Encoding UTF8`
- `Out-File`／`Set-Content`／`Add-Content` 一律帶 `-Encoding UTF8`
- 導出檔案用 `>` 時改成 `| Out-File -Encoding UTF8 <path>` 或 `| Set-Content -Encoding UTF8 <path>`
- 例外：`-Tail N` 仍要一起寫（`Get-Content <path> -Tail 80 -Encoding UTF8`）

```powershell
Get-Content "$env:LOCALAPPDATA\hachitype\tsf.log" -Tail 120 -Encoding UTF8
& "C:\Program Files\hachitype\ht-tsf-smoke.exe" --json | Out-File -Encoding UTF8 "$env:TEMP\doctor.json"
```

## 長指令一律前景

`cargo nextest`、`cargo test`、`scripts/check.sh`、`gh run watch` 等長指令一律前景跑完再回報。不要丟背景後結束回合：背景結果不會回到對話，agent 會卡在 idle。

管理 agent 時，`team.prompt` 只負責送出；完成訊號是 task 自己呼叫 `team.done`。brief 一定要寫「最後呼叫 `team.done({ path: <result> })`，只回 `done: <path>`」；沒收到完成通知就是還沒完成，不要用 sleep 輪詢。

## 內圈測試與並行度

task agent（含自己驗證）**只能**用：

```sh
scripts/test-plan.sh --run
```

它從 `git diff main` 推出受影響的 crate 與模組，底層用 nextest，最後補 `cargo test --doc`（nextest 不跑 doctest）。預設不加 `--run` 只印建議指令。

**禁止**在 task 內直接跑 `cargo nextest run --workspace`、`cargo test --workspace`，或自行拼多個 `-p` 的全量測試。需要更大範圍時，在回報寫明原因，由 orchestrator 決定是否另開 checker——多 agent 同時全量測試曾把 load 推到 110（20 核）。

這不是 gate。checker 與 Linux CI 一律 `cargo nextest run --workspace` 加 `cargo test --workspace --doc`，不准用 test-plan 取代或縮小 gate 範圍。Windows 的 `windows-msvc-1`／`windows-msvc-2` 已改用 nextest partition（`--partition slice:1/2` 加 `slice:2/2`，另補 doctest；版本釘在 `mise.toml`，與 CI 的 `NEXTEST_VERSION` 一致，CI 每次 run 都驗證 partition 覆蓋）；`test-windows` 仍跑 `cargo test --workspace --no-fail-fast --exclude ht-settings-ui`（驗的是沒有資料包也能編過、跑得動）。詳細規則看 `docs/port/testing.md`。

checker 跑完整 gate 時遵守並行度，走 `scripts/test-run.sh`（槽位＋背壓＋引擎令牌，自動決定執行緒數）：

```sh
scripts/test-run.sh workspace
scripts/test-run.sh core
scripts/test-run.sh engine
```

槽位預設 4 個（`HT_TEST_SLOTS` 可改），等槽位上限 `HT_TEST_WAIT` 秒（預設 600），逾時不跑；單一 run 的執行緒上限 `max(1, 0.9 × cores)`（`HT_TEST_THREADS` 可覆寫），引擎數另外由 token 上限限制（見下）。細節與理由見 `docs/port/testing.md`。

理由：`ht-engine` 的整合測試每個會 spawn 一個引擎子行程；同時引擎數由 `ht_testdata::token` 的 byte-range 令牌池限制——鎖檔 `<tmp>/opencode/ht-test-tokens`，令牌數 `HT_TEST_TOKENS`（腳本預設 `max(2, 1.5 × cores)`，20 核 → 30；所有 run 共用，單 run 上限 0.9 × cores）。測試在 spawn 前取令牌、引擎結束立刻釋放，等待中的測試馬上接手；行程被 `kill -9` 時鎖由作業系統釋放，不會留殘鎖。所以 `-j` 不必再為引擎折半。20 核上跑滿載再加多個 agent 會超賣到 load 100 以上，同時跑 gate 的 agent 不要超過 3 個。

clippy／check 統一走 `scripts/check.sh`：

```sh
scripts/check.sh --workspace --all-targets -- -D warnings
```

有 mbx 就用共用編譯快取（多 worktree 省空間，暖命中約 1.7s），沒有就退回 cargo；`HT_NO_MBX=1` 會加上 `MBX_DISABLE=1` 強制走真正的 cargo。

mbx 只在明確呼叫時生效（`mbx ...`、`scripts/check.sh`）；plain `cargo` 走真 cargo，不經過共用快取。這是刻意留的逃生口：release 打包、簽章這類不能共用 hard link 的流程本來就該走真 cargo。要讓某條 cargo 指令強制繞過 mbx 用 `MBX_DISABLE=1`（`scripts/check.sh` 的 `HT_NO_MBX=1` 等價）。`[wrappers.cargo]` 與 `[env] _.path` 只在 mise 啟動的 shell 內有效，agent 的非互動 shell 吃不到，不要依賴。細節看 `docs/port/mbx.md`。

## 出貨 bin 與 dev 工具

`cargo build --release --workspace` 只建出貨的 5 支 bin（`ht-engine`、
`ht-engine-launcher`、`ht-cli`、`ht-settings-ui`、`ht-tsf-smoke`，與
`installer/build.ps1` 的 `$shippedBins` 一致）。開發工具靠
`required-features = ["dev"]` 擋住，要 `--features dev` 才建：`ht-cli` 有
`candle-zh-check`、`ja-cost`、`ja-eval`、`jinen-eval`、`jinen-gate`、
`zh-calibrate`、`zh-lexmerge`、`settle-eval`；`ht-jadic` 在 `ht-jadic`、`ht-englishpack` 在
`ht-englishpack`。跑它們時要自己帶 feature
與 `-p`，例如 `cargo run --release -p ht-cli --features dev --bin jinen-gate -- ...`。
新增 bin 時先決定出貨還是開發：開發工具就標 `required-features = ["dev"]`，
不要放進 `installer/build.ps1` 的 `$shippedBins` 或 CI 的出貨清單。

## 測試資料根目錄

`HT_TESTDATA` 要指到資料根目錄（repo 上一層的 `hachitype-data`）：

```sh
export HT_TESTDATA="$(git rev-parse --path-format=absolute --git-common-dir)/../../hachitype-data"
```

主 repo 與 worktree 都適用。不要指到 `ht-testdata` 子目錄：`ht-data` 的 `real_data_root_verifies` 會找不到 `packs/`，出現 `MissingRequired { role: "ja_lexicon" }`。這是環境變數問題，不要為了解決它把舊模型檔複製回資料根目錄。

**不得在 repo 內寫死開發機絕對路徑**（資料根目錄、它的上一層、任何 `/mnt/...` 或 Windows 磁碟機路徑）：程式碼、腳本、建置檔一律用相對路徑（像上面用 git 推導）或環境變數；文件可以引用外部路徑，但必須標明是外部參照、不得在執行期依賴。`scripts/check-brand.py` 的 allowlist 只放寬這類外部參照，不是讓 repo 依賴開發機路徑的許可；新增允許條目前要正當理由。

## 專案相容性原則（2026-11 起）

使用者明確表示：現在是內部開發，可以 breaking change、不需要向前相容。

- legacy 分支、舊引擎相容層、死欄位直接刪，不要為了相容留 if。
- 但不得改變目前的使用約束：按鍵手感、候選順序、Enter 語意、游標行為。
- 重構的驗收標準是「行為不變、覆蓋不減」，不是「相容舊版」。
- 文件裡若寫「舊引擎沒有 X 時…」的相容敘述，可以一起刪。

## 前身專案（0c-ime）

`0c-ime`（Go、AGPL-3.0、同一著作權人）是本專案的前身。以下對前身的提及是必要出處，**不得刪除或改名**：

- `legal/THIRD-PARTY-NOTICES.md` 與 `legal/RUST-THIRD-PARTY-NOTICES.md`：AGPL-3.0 出處與移植檔案清單。
- `docs/history.md`、`README.md`：專案沿革與資料來源。
- 資料檔的舊 `0CJADIC` 檔頭 magic：2026-12-14 起改為 `HTJADIC`，舊 magic 只保留在拒絕舊 pack 的明確錯誤與測試裡，不是品牌字串；前身出處仍保留在 legal／history／README 沿革。

`scripts/check-brand.py` 是全 repo 的舊品牌前綴守門（已接進 lint 與 CI 的 `linux` job）；它的 allowlist 只放寬上述出處與 repo 外部的資料根路徑，不要放寬到品牌字串本身。

## Checker 的 ht 專屬檢查

- 驗的是「疊在最新 main 上」的狀態，不是分支自己的 base。在 repo 上一層的 `../wt/check-<name>` 開 scratch worktree，`git worktree add --detach` 到最新 `main`，再依序 cherry-pick 要驗的 commit；驗完 `git worktree remove --force`。
- 分支落後 main 就回報落後，不要自己 rebase。
- 建置產物一律留在 worktree 的 `target/`（mbx 會接管），不要設 `CARGO_TARGET_DIR` 到 `/tmp`。曾經有 31 個 checker 把 `CARGO_TARGET_DIR=/tmp/opencode/*-head-target` 留在 `/tmp`，每個 17–20 GB，累積 420 GB 把 root 塞滿（`/` 與 `/tmp` 同一顆 NVMe）。真的要另一個產物目錄，用 `<建置根>/targets/<name>`（本機外部目錄），驗完自己 `rm -rf`。
- 重測試不用拿鎖：延遲預算測試自 2026-12-07 改量 CPU time（共用 helper `ht_testdata::cpu`），同時跑多個 nextest 不會再讓時間斷言偽失敗，gate 已移除 `flock /tmp/opencode/cargo-test.lock`。綁固定資源的測試一律用 per-process 唯一路徑（pid＋時間戳）；2026-12-07 稽核沒有需要序列化的測試。剩下的 wall-clock 斷言只有 `ht-engine` 的 `prewarm`（載入＋預熱 < 5s／首鍵中位 < 500ms，IO-bound，門檻寬）；若因平行負載偽失敗，重跑該測試即可，不要把鎖加回 gate。
- 有動 Windows 專屬程式時，`x86_64-pc-windows-msvc` 與 `i686-pc-windows-msvc` 都要 `cargo check` 與 `cargo clippy -D warnings`。Windows target 的 clippy 排除 `ht-settings-ui`、跑整個 workspace（它的 GPUI C 資源只能在 Windows 編，Linux 上 build.rs 會失敗；2026-12-11 實測兩 target 各約 26 秒通過）：

  ```sh
  scripts/check.sh --workspace --all-targets --exclude ht-settings-ui --target x86_64-pc-windows-msvc -- -D warnings
  scripts/check.sh --workspace --all-targets --exclude ht-settings-ui --target i686-pc-windows-msvc -- -D warnings
  ```

  CI `linux` job 的 Windows target 型別檢查排除 `ht-cli` 與 `ht-settings-ui`；`ht-cli` 在 Linux 已能編 Windows target（2026-12-11 實測），但 CI 等驗證通過前仍排除，本機可以補跑。只挑 crate 會漏：`ht-tsf` 的 `service`、`edit`、`keys`、`ipc`、`langbar`、`cuas`、`uielement` 等十餘個模組都是 `#[cfg(windows)]`（見 `crates/ht-tsf/src/lib.rs`），Linux 只編跨平台模組，Linux 的 workspace clippy 看不到這些程式碼。
- 行為要用引擎實際走的路徑驗，不要只跑 `ht-cli` 的 stateless 路徑：`load_engine_data` → `EngineData::session_config(Mode::Mixed)` → 逐鍵 `Session::press`。時間量測一律用 release；debug 的 wall-clock 不可信。
- Linux 驗不到 Windows GUI 與 named pipe runtime，回報必須明寫這點，不能把靜態檢查講成「已驗證畫面」。

## Merger 的 ht 專屬前提

- 併入一律 `git merge --no-ff <分支>`：保留 merge commit、不 fast-forward、不 cherry-pick、不 squash、不 rebase。這是本 repo 的慣例（main 上每個任務都是 merge commit）；不要照自己的預設規則改方式。
- 發版前確認資料包（`HT_DATA_BUNDLE_*`）已包含這一版需要的檔案，否則 install-smoke 一定失敗。查法：

  ```sh
  gh variable list | grep HT_DATA
  ```

- 發版步驟以 `team.release` 為準。
- 不要關 worktree、不要刪分支；收尾是 orchestrator 的事。

## 收尾

全部由 orchestrator 操作 `team.cleanup`，順序固定：

1. checker PASS 後：`team.cleanup({ workspace })` 收 task 的 worktree 與 session，分支留給 merger。
2. merge 完成後：`team.cleanup({ name: "<name>-check" })`、`team.cleanup({ name: "<name>-merge" })` 關掉 checker、merger 的 tab 與 session；再 `team.cleanup({ repo, branch })` 刪掉已合併的分支。
3. task 失敗或被放棄：`team.cleanup({ workspace, repo, branch })` 一次收乾淨。

再確認：

```sh
git worktree list
df -h / <建置根>
```

- 分支一進 main（即使是「只併不發版」）就可以刪，不要累積。
- task 失敗或被放棄也要 `team.cleanup`，不要只收成功的。
- 合併後回收 worktree 要用 `mbx gc`（或 `scripts/mbx-gc.sh --yes`）：worktree 刪掉只會讓 hard link 消失，mbx 的 store 不會自己縮小。
- 要回收編譯快取空間不要用 `cargo clean`：它不會釋放 mbx 的 store。先跑 `scripts/mbx-gc.sh` 看 dry-run 摘要，確定要清再加 `--yes`（等於 `mbx gc`）。mbx 的 clippy 產物在 `target/check/<triple>/debug`（host 是 `target/check/debug`），cargo 的是 `target/<triple>/debug`。
- `herdr worktree remove` 預設會拒絕有未提交變更的 worktree；確定要丟掉才加 `--force`。
- 關 tab 會一起殺掉裡面的 agent。收尾前確認該 agent 已經沒有工作；還要用 checker／merger 就一直留著 tab。
- 刪分支前先確認 patch 已在 main：`git cherry main <branch>` 沒有 `+` 開頭的行。曾經併入但被改寫過的分支（cherry-pick 後 SHA 不同）要用 `-D`。
- `/tmp/opencode` 只放小檔案與短命產物；建置產物要在 `<建置根>`（本機外部目錄）。看到 `/tmp/opencode/*-target`、`*-target-*` 這類目錄就直接 `rm -rf`。
- 磁碟超過 70% 時清 `target/debug`（`cargo clean --profile dev`），保留 release 與 Windows target；mbx 的空間另外用 `scripts/mbx-gc.sh`（先 dry-run）回收，`cargo clean` 清不到它。

小心 `herdr workspace close <id> --group`：它會關掉整個 linked-worktree group，包含其他還在跑的 task workspace。收尾一律用 `team.cleanup`，不要用 `workspace close --group`。

有問題：先在 worktree 裡修，不要直接改 main；修不動就留著回報，不要硬合。
