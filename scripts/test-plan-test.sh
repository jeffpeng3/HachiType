#!/usr/bin/env bash
# scripts/test-plan.sh 的案例測試：全部走 --files 或假 repo，不編譯、不執行
# 測試；test-plan 會跑 cargo metadata 查 target 清單（不編譯），假 repo 故意
# 讓 cargo metadata 失敗，驗證 fallback。
set -euo pipefail
cd "$(dirname "$0")/.."

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
OUT=$tmp/out
fail=0

plan() {
  bash scripts/test-plan.sh "$@" >"$OUT"
}

# 跑 --run 並回傳 exit status；stdout 與 stderr 都收進 $OUT。
run_plan() {
  local status=0
  bash scripts/test-plan.sh "$@" >"$OUT" 2>&1 || status=$?
  printf '%s' "$status"
}

expect() {
  local desc=$1 text=$2
  if grep -Fq -- "$text" "$OUT"; then
    printf 'ok   %s\n' "$desc"
  else
    printf 'FAIL %s（找不到：%s）\n' "$desc" "$text"
    sed 's/^/     /' "$OUT"
    fail=1
  fi
}

reject() {
  local desc=$1 text=$2
  if grep -Fq -- "$text" "$OUT"; then
    printf 'FAIL %s（不該出現：%s）\n' "$desc" "$text"
    sed 's/^/     /' "$OUT"
    fail=1
  else
    printf 'ok   %s\n' "$desc"
  fi
}

expect_status() {
  local desc=$1 want=$2 got=$3
  if [[ $got == "$want" ]]; then
    printf 'ok   %s\n' "$desc"
  else
    printf 'FAIL %s（預期 exit %s，得到 %s）\n' "$desc" "$want" "$got"
    sed 's/^/     /' "$OUT"
    fail=1
  fi
}

echo '== 只改 crates/ht-core/src/session/mixed.rs =='
plan --files crates/ht-core/src/session/mixed.rs
expect 'ht-core 帶模組過濾' "cargo nextest run --locked -p ht-core -E 'test(/session::mixed/)'"
expect 'ht-core 補 doctest' 'cargo test --locked -p ht-core --doc'
expect '理由寫出 crate 與模組' 'crates/ht-core/src/session/mixed.rs → ht-core，模組 session::mixed'
reject '不是 workspace' 'cargo nextest run --locked --workspace'

echo '== 只改 crates/ht-tsf/src/service.rs =='
plan --files crates/ht-tsf/src/service.rs
expect 'ht-tsf 帶模組過濾' "cargo nextest run --locked -p ht-tsf -E 'test(/service/)'"
expect '理由寫出 ht-tsf' '模組 service'
reject '沒有跑到 ht-core' '-p ht-core'

echo '== 只改 Cargo.toml =='
plan --files Cargo.toml
expect 'Cargo.toml 跑 workspace' 'cargo nextest run --locked --workspace'
expect 'workspace 補 doctest' 'cargo test --locked --workspace --doc'
expect '理由說明依賴設定' '整個 workspace（依賴或 workspace 設定）'
reject '沒有 -p 選擇' 'cargo nextest run --locked -p'

echo '== 只改 Cargo.lock =='
plan --files Cargo.lock
expect 'Cargo.lock 跑 workspace' 'cargo nextest run --locked --workspace'
expect 'Cargo.lock 補 doctest' 'cargo test --locked --workspace --doc'

echo '== 只改 docs/ =='
plan --files docs/port/testing.md
expect 'docs 不跑 Rust 測試' '（無，這次改動不影響 Rust 測試）'
expect '理由標成不影響測試' 'docs/port/testing.md → 不影響 Rust 測試'
reject 'docs 不產生 nextest 指令' 'cargo nextest run'

echo '== 只改 scripts/ =='
plan --files scripts/test-plan.sh
expect 'scripts 不跑 Rust 測試' 'scripts/test-plan.sh → 不影響 Rust 測試'
reject 'scripts 不產生 nextest 指令' 'cargo nextest run'

echo '== 只改 installer/ =='
plan --files installer/validate-linux.sh
expect 'installer 不跑 Rust 測試' 'installer/validate-linux.sh → 不影響 Rust 測試'
expect 'installer 提醒 doctor' 'doctor'
expect 'installer 有額外提醒' 'installer 改動要另外驗 doctor'
reject 'installer 不產生 nextest 指令' 'cargo nextest run'

echo '== 只改 crates/ht-core/tests/foo.rs =='
plan --files crates/ht-core/tests/foo.rs
expect '整合測試用 --test' 'cargo nextest run --locked -p ht-core --test foo'
expect '整合測試補 doctest' 'cargo test --locked -p ht-core --doc'
expect '理由寫出 --test' '整合測試 foo（--test foo）'
reject '不是模組過濾' 'session::'

echo '== 只改 crates/ht-core/tests/foo/main.rs =='
plan --files crates/ht-core/tests/foo/main.rs
expect '目錄形式整合測試用 --test' 'cargo nextest run --locked -p ht-core --test foo'

echo '== 測試共用目錄 tests/common/mod.rs =='
plan --files crates/ht-core/tests/common/mod.rs
expect '共用模組跑整包' 'cargo nextest run --locked -p ht-core'
expect '理由標成整包' '測試共用目錄，整包'
reject '共用模組不加 --test common' '--test common'

echo '== 未追蹤／未知路徑 =='
plan --files some/unknown/file.bin
expect '未知路徑跑 workspace' 'cargo nextest run --locked --workspace'
expect '未知路徑補 doctest' 'cargo test --locked --workspace --doc'
expect '理由標成無法判斷' 'some/unknown/file.bin → 整個 workspace（無法判斷的路徑）'

echo '== 同一 crate 的多個模組合成一條 -E =='
plan --files crates/ht-core/src/session/mixed.rs crates/ht-core/src/session/input_style.rs
expect '同 crate 多模組合成一條 -E' "cargo nextest run --locked -p ht-core -E 'test(/session::input_style/)|test(/session::mixed/)'"
expect '多個模組只補一次 doctest' 'cargo test --locked -p ht-core --doc'
reject '不再每個模組一條（mixed）' "-E 'test(/session::mixed/)'"
reject '不再每個模組一條（input_style）' "-E 'test(/session::input_style/)'"

echo '== src/lib.rs 跑整包 =='
plan --files crates/ht-core/src/lib.rs
expect 'lib.rs 整包' 'crates/ht-core/src/lib.rs → ht-core（整包）'
expect 'lib.rs 產生 crate 指令' 'cargo nextest run --locked -p ht-core'
reject 'lib.rs 不當成模組' 'ht-core lib'

echo '== binary-only crate 不補 doctest =='
plan --files crates/ht-tsf-smoke/src/main.rs
expect 'ht-tsf-smoke 整包 nextest 指令還在' 'cargo nextest run --locked -p ht-tsf-smoke'
reject 'ht-tsf-smoke 不補 doctest' 'cargo test --locked -p ht-tsf-smoke --doc'
expect 'ht-tsf-smoke 跳過理由寫出來' 'ht-tsf-smoke 沒有 lib target'

plan --files crates/ht-settings-ui/src/main.rs
expect 'ht-settings-ui 整包 nextest 指令還在' 'cargo nextest run --locked -p ht-settings-ui'
reject 'ht-settings-ui 不補 doctest' 'cargo test --locked -p ht-settings-ui --doc'

echo '== crate 根目錄 build.rs 跑 workspace =='
plan --files crates/ht-core/build.rs
expect 'crate build.rs 跑 workspace' '整個 workspace（build script）'

echo '== src 內的 build.rs 視為模組 =='
plan --files crates/ht-core/src/lattice/build.rs
expect 'src build.rs 當模組' 'crates/ht-core/src/lattice/build.rs → ht-core，模組 lattice::build'
expect 'src build.rs 用 nextest 過濾' "cargo nextest run --locked -p ht-core -E 'test(/lattice::build/)'"
reject 'src build.rs 不跑 workspace' 'cargo nextest run --locked --workspace'

echo '== docs 與程式碼混合 =='
plan --files docs/port/foo.md crates/ht-engine/src/lib.rs
expect '程式碼照跑' 'cargo nextest run --locked -p ht-engine'
expect 'docs 仍標不影響' 'docs/port/foo.md → 不影響 Rust 測試'

echo '== --run 明講不是 gate，且 docs 不執行任何指令 =='
plan --files docs/port/testing.md --run
expect 'run 模式提醒不是 gate' '這不是 gate；gate（checker／CI）要跑完整 workspace'
expect 'run 模式沒有要跑的測試' '沒有需要執行的 Rust 測試'
reject 'run 模式不執行 cargo' '+ cargo'

# 用假 cargo 驗 --run 的 exit code 分流：不編譯、不真的跑測試。
fakebin=$tmp/fakebin
mkdir -p "$fakebin"
fake_cargo() {
  cat >"$fakebin/cargo" <<'SH'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_CARGO_LOG"
case "$*" in
  nextest\ run\ --locked\ -p\ ht-core\ -E\ *) exit "${FAKE_NEXTEST_FILTER_STATUS:-4}" ;;
  nextest\ run\ --locked\ -p\ ht-core) exit "${FAKE_CRATE_STATUS:-0}" ;;
  test\ --locked\ -p\ ht-core\ --doc) exit "${FAKE_DOCTEST_STATUS:-0}" ;;
  *) exit 0 ;;
esac
SH
  chmod +x "$fakebin/cargo"
}
fake_log=$tmp/fake-cargo.log
run_fake() {
  : >"$fake_log"
  PATH="$fakebin:$PATH" FAKE_CARGO_LOG="$fake_log" run_plan "$@"
}

echo '== --run：模組 filter 選到 0 條（exit 4）退回 crate 全跑 =='
fake_cargo
status=$(run_fake --files crates/ht-core/src/session/mixed.rs --run)
expect_status 'exit 4 fallback 後 exit 0' 0 "$status"
expect '說明改用 crate 全跑' "test-plan: 模組 filter 沒有符合的測試，改用 -p ht-core 全跑：cargo nextest run --locked -p ht-core -E 'test(/session::mixed/)'"
if grep -Fxq 'nextest run --locked -p ht-core' "$fake_log"; then
  printf 'ok   有真的執行 fallback 的 crate 全跑\n'
else
  printf 'FAIL 沒有執行 fallback 的 crate 全跑\n'
  sed 's/^/     /' "$fake_log"
  fail=1
fi

echo '== --run：exit 4 只對帶 -E 的 nextest 生效，doctest 的 4 仍算失敗 =='
fake_cargo
status=$(FAKE_NEXTEST_FILTER_STATUS=0 FAKE_DOCTEST_STATUS=4 run_fake --files crates/ht-core/src/session/mixed.rs --run)
expect_status 'doctest exit 4 維持失敗' 4 "$status"
expect 'doctest exit 4 中止訊息' 'test-plan: 指令失敗（exit 4）：cargo test --locked -p ht-core --doc'
reject 'doctest exit 4 不走 fallback' '沒有符合的測試'

echo '== --run：其他非 0（exit 1）立刻中止，不當成 fallback =='
fake_cargo
status=$(FAKE_NEXTEST_FILTER_STATUS=1 run_fake --files crates/ht-core/src/session/mixed.rs --run)
expect_status 'exit 1 立刻中止' 1 "$status"
expect 'exit 1 中止訊息' 'test-plan: 指令失敗（exit 1）：cargo nextest run --locked -p ht-core -E'
reject 'exit 1 不走 fallback' '沒有符合的測試'
if grep -Fxq 'nextest run --locked -p ht-core' "$fake_log"; then
  printf 'FAIL exit 1 之後不該再跑 crate 全跑\n'
  sed 's/^/     /' "$fake_log"
  fail=1
else
  printf 'ok   exit 1 之後沒有 crate 全跑\n'
fi

echo '== --run：fallback 的 crate 全跑失敗也要中止 =='
fake_cargo
status=$(FAKE_CRATE_STATUS=1 run_fake --files crates/ht-core/src/session/mixed.rs --run)
expect_status 'fallback 失敗會中止' 1 "$status"
expect 'fallback 失敗中止訊息' 'test-plan: 指令失敗（exit 1）：cargo nextest run --locked -p ht-core'

echo '== 位置參數也能指定檔案 =='
plan crates/ht-tsf/src/service.rs
expect '位置參數走檔案清單' "cargo nextest run --locked -p ht-tsf -E 'test(/service/)'"

echo '== --help =='
plan --help
expect 'help 有用法' '用法：scripts/test-plan.sh'
expect 'help 說明不是 gate' '這不是 gate'
expect 'help 說明 exit 4 fallback' '模組 filter 選不到測試'

echo '== git 模式：分支上的變更與未追蹤檔案 =='
repo=$tmp/repo
mkdir -p "$repo/scripts" "$repo/crates/ht-core/src/session"
cp scripts/test-plan.sh "$repo/scripts/test-plan.sh"
cat >"$repo/Cargo.toml" <<'TOML'
[workspace]
members = ["crates/ht-core"]
TOML
cat >"$repo/crates/ht-core/Cargo.toml" <<'TOML'
[package]
name = "ht-core"
version = "0.0.0"
edition = "2021"
TOML
printf 'pub fn before() {}\n' >"$repo/crates/ht-core/src/session/mixed.rs"
git -C "$repo" init -q -b main
git -C "$repo" add -A
git -C "$repo" -c user.name=test -c user.email=test@example.com commit -qm base

printf '\n// changed\n' >>"$repo/crates/ht-core/src/session/mixed.rs"
(cd "$repo" && bash scripts/test-plan.sh) >"$OUT"
expect 'git diff 抓到已追蹤變更' "cargo nextest run --locked -p ht-core -E 'test(/session::mixed/)'"
reject 'git 模式不是 workspace' 'cargo nextest run --locked --workspace'
# 假 repo 的 ht-core 沒有 lib／bin target，cargo metadata 會失敗；
# fallback 要維持舊行為：doctest 照補，並提醒查詢失敗。
expect 'metadata 失敗 fallback 仍補 doctest' 'cargo test --locked -p ht-core --doc'
expect 'metadata 失敗有提醒' 'cargo metadata 查詢失敗'

printf 'x\n' >"$repo/untracked.bin"
(cd "$repo" && bash scripts/test-plan.sh) >"$OUT"
expect '未追蹤檔案跑 workspace' 'cargo nextest run --locked --workspace'
expect '未追蹤檔案補 doctest' 'cargo test --locked --workspace --doc'
expect '未追蹤檔案列在理由' 'untracked.bin → 整個 workspace（無法判斷的路徑）'

echo
if ((fail)); then
  echo 'test-plan-test: FAIL'
  exit 1
fi
echo 'test-plan-test: PASS'
