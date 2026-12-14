#!/usr/bin/env bash
# test-plan.sh：從 git diff 或明確檔案清單推算「內圈該跑哪些 crate 與模組」。
#
# 只印建議指令，--run 才執行。內圈用 cargo nextest；doctest 因為 nextest
# 不跑，另外接一行 cargo test --locked --doc，但只補有 lib target 的 crate：
# binary-only crate（例如 ht-tsf-smoke、ht-settings-ui）跑 --doc 會
# exit 101，用 cargo metadata 過濾。這不是 gate：checker 與 Linux CI 跑
# `cargo nextest run --locked --workspace` 加 `cargo test --locked --workspace --doc`。
set -euo pipefail

usage() {
  cat <<'EOF'
用法：scripts/test-plan.sh [--base <ref>] [--files <path>[,<path>...]]... [path ...] [--run]

從 git diff（預設 base main，取 merge-base）或明確檔案清單，推算內圈建議的
crate 與模組測試。預設只印指令，不執行。

  --base <ref>   比較基準，預設 main
  --files <path> 直接指定檔案，可重複或逗號分隔；指定後不讀 git
  <path>         也可以直接把檔案路徑放在位置參數
  --run          執行建議指令；模組 filter 選不到測試（nextest exit 4）時
                 改用 `cargo nextest run --locked -p <crate>` 全跑，其他非 0 照舊中止
  -h, --help     顯示這段說明

內圈用 `cargo nextest run`；doctest 由 nextest 另外補上 `cargo test --locked --doc`，
但只補有 lib target 的 crate；binary-only 的 crate 跳過，否則 cargo 會
exit 101（no library targets found）。
這不是 gate。gate（checker／Linux CI）跑 `cargo nextest run --locked --workspace` 加
`cargo test --locked --workspace --doc`。
EOF
}

base=main
do_run=0
explicit=0
files=()

while (($# > 0)); do
  case "$1" in
    --base)
      [[ $# -ge 2 ]] || { echo 'test-plan: --base 缺值' >&2; exit 2; }
      base=$2
      shift 2
      ;;
    --base=*)
      base=${1#*=}
      shift
      ;;
    --files)
      explicit=1
      shift
      while (($# > 0)) && [[ $1 != --* ]]; do
        IFS=',' read -r -a parts <<<"$1"
        files+=("${parts[@]}")
        shift
      done
      ;;
    --files=*)
      explicit=1
      IFS=',' read -r -a parts <<<"${1#*=}"
      files+=("${parts[@]}")
      shift
      ;;
    --run)
      do_run=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    -*)
      echo "test-plan: 未知參數 $1" >&2
      usage >&2
      exit 2
      ;;
    *)
      explicit=1
      files+=("$1")
      shift
      ;;
  esac
done

root=$(git rev-parse --show-toplevel 2>/dev/null) || {
  echo 'test-plan: 目前目錄不在 git repo 內' >&2
  exit 2
}
cd "$root"

if ((explicit)) && ((${#files[@]} == 0)); then
  echo 'test-plan: --files 沒有給路徑' >&2
  exit 2
fi

changed=()
if ((explicit)); then
  changed=("${files[@]}")
else
  merge_base=$(git merge-base "$base" HEAD) || {
    echo "test-plan: 找不到 $base 與 HEAD 的共同祖先" >&2
    exit 2
  }
  while IFS= read -r path; do
    [[ -n $path ]] && changed+=("$path")
  done < <(git diff --name-only "$merge_base")
  while IFS= read -r path; do
    [[ -n $path ]] && changed+=("$path")
  done < <(git ls-files --others --exclude-standard)
fi

normalize() {
  local path=$1
  path=${path//\\//}
  if [[ $path == "$root"/* ]]; then
    path=${path#"$root"/}
  fi
  while [[ $path == ./* ]]; do
    path=${path#./}
  done
  while [[ $path == */ && $path != / ]]; do
    path=${path%/}
  done
  printf '%s' "$path"
}

crate_package() {
  local dir=$1 manifest="crates/$1/Cargo.toml" name=
  if [[ -f $manifest ]]; then
    name=$(awk '
      /^\[package\]/ { in_pkg = 1; next }
      /^\[/ { in_pkg = 0 }
      in_pkg && /^name[[:space:]]*=/ {
        sub(/^name[[:space:]]*=[[:space:]]*"/, "")
        sub(/".*$/, "")
        print
        exit
      }
    ' "$manifest")
  fi
  printf '%s' "${name:-$dir}"
}

declare -A crate_whole=()
declare -A crate_modules=()
declare -A crate_tests=()
declare -A doctest_crates=()
declare -A seen=()
workspace=0
installer_changed=0
reasons=()

# 判定哪些 package 有 lib 系 target（lib／rlib／proc-macro／dylib／cdylib）。
# binary-only crate 跑 `cargo test --locked -p <crate> --doc` 會 exit 101（no library
# targets found），所以補 doctest 前先用 cargo metadata --no-deps 過濾：不編譯、
# 不解析依賴，實測 ~0.1s。查詢或解析失敗時 fallback 到舊行為：全部補
# doctest，寧可多跑也不吞掉真的 doctest 失敗。
declare -A crate_has_doc=()
doc_query_done=0
doc_query_ok=0
doc_query_err=
doc_skipped=()

query_doc_targets() {
  if ((doc_query_done)); then
    return 0
  fi
  doc_query_done=1

  local json tmp_err parsed name flag
  tmp_err=$(mktemp)
  if ! json=$(cargo metadata --no-deps --format-version 1 2>"$tmp_err"); then
    doc_query_ok=0
    doc_query_err=$(head -n1 "$tmp_err")
    rm -f "$tmp_err"
    return 0
  fi
  rm -f "$tmp_err"

  if ! parsed=$(python3 - "$json" <<'PY'
import json
import sys

LIB_KINDS = {"lib", "rlib", "proc-macro", "dylib", "cdylib"}
data = json.loads(sys.argv[1])
for pkg in data["packages"]:
    has = any(kind in LIB_KINDS for t in pkg["targets"] for kind in t["kind"])
    print(pkg["name"], "1" if has else "0")
PY
  ); then
    doc_query_ok=0
    doc_query_err='python3 解析 cargo metadata 失敗'
    return 0
  fi

  doc_query_ok=1
  while read -r name flag; do
    [[ -n $name ]] && crate_has_doc[$name]=$flag
  done <<<"$parsed"
  return 0
}

for raw in "${changed[@]}"; do
  path=$(normalize "$raw")
  [[ -n $path ]] || continue
  [[ -z ${seen[$path]:-} ]] || continue
  seen[$path]=1

  case "$path" in
    docs|docs/*|scripts|scripts/*)
      reasons+=("$path → 不影響 Rust 測試")
      ;;
    installer|installer/*)
      installer_changed=1
      reasons+=("$path → 不影響 Rust 測試（installer 改動請跑 installer/validate-linux.sh 與 ht-tsf-smoke --json doctor）")
      ;;
    Cargo.toml|Cargo.lock|*/Cargo.toml|*/Cargo.lock)
      workspace=1
      reasons+=("$path → 整個 workspace（依賴或 workspace 設定）")
      ;;
    build.rs)
      workspace=1
      reasons+=("$path → 整個 workspace（build script）")
      ;;
    crates/*/*)
      rel=${path#crates/}
      crate_dir=${rel%%/*}
      rest=${rel#*/}
      crate=$(crate_package "$crate_dir")
      if [[ ! $crate =~ ^[A-Za-z0-9_.-]+$ ]]; then
        workspace=1
        reasons+=("$path → 整個 workspace（crate 名稱無法解析）")
        continue
      fi

      if [[ $rest == build.rs ]]; then
        workspace=1
        reasons+=("$path → 整個 workspace（build script）")
        continue
      fi

      case "$rest" in
        src/lib.rs|src/main.rs|src/mod.rs|src/bin/*)
          crate_whole[$crate]=1
          reasons+=("$path → $crate（整包）")
          ;;
        src/*.rs)
          module=${rest#src/}
          module=${module%.rs}
          if [[ $module == */mod ]]; then
            module=${module%/mod}
          fi
          module=${module//\//::}
          if [[ $module =~ ^[A-Za-z0-9_]+(::[A-Za-z0-9_]+)*$ ]]; then
            crate_modules[$crate]+="$module"$'\n'
            reasons+=("$path → $crate，模組 $module")
          else
            workspace=1
            reasons+=("$path → 整個 workspace（模組路徑無法解析）")
          fi
          ;;
        tests/*)
          test_rel=${rest#tests/}
          if [[ $test_rel == */* ]]; then
            test_name=${test_rel%%/*}
            if [[ $test_rel == "$test_name/main.rs" && $test_name =~ ^[A-Za-z0-9_.-]+$ ]]; then
              crate_tests[$crate]+="$test_name"$'\n'
              reasons+=("$path → $crate，整合測試 $test_name（--test $test_name）")
            else
              crate_whole[$crate]=1
              reasons+=("$path → $crate（測試共用目錄，整包）")
            fi
          elif [[ $test_rel == *.rs ]]; then
            test_name=${test_rel%.rs}
            if [[ $test_name =~ ^[A-Za-z0-9_.-]+$ ]]; then
              crate_tests[$crate]+="$test_name"$'\n'
              reasons+=("$path → $crate，整合測試 $test_name（--test $test_name）")
            else
              workspace=1
              reasons+=("$path → 整個 workspace（測試名稱無法解析）")
            fi
          else
            workspace=1
            reasons+=("$path → 整個 workspace（無法判斷的 tests 檔案）")
          fi
          ;;
        benches/*|examples/*)
          crate_whole[$crate]=1
          reasons+=("$path → $crate（整包，其他 Cargo target）")
          ;;
        *)
          workspace=1
          reasons+=("$path → 整個 workspace（無法判斷的 crate 內檔案）")
          ;;
      esac
      ;;
    crates/*)
      # crate 目錄本身或 crate 根目錄下的非原始碼檔案。
      workspace=1
      reasons+=("$path → 整個 workspace（無法判斷的 crate 檔案）")
      ;;
    *)
      workspace=1
      reasons+=("$path → 整個 workspace（無法判斷的路徑）")
      ;;
  esac
done

sorted_keys() {
  local -n map=$1
  local key
  for key in "${!map[@]}"; do
    printf '%s\n' "$key"
  done | sort -u
}

commands=()
# 模組 filter 指令 → crate。--run 時 nextest 對「filterset 沒選到任何測試」
# 回 exit 4，只有這裡登記的指令可以把它當成「沒選到」並退回 crate 全跑；
# cargo test --locked --doc 或沒 filter 的 nextest 拿到 4 仍算失敗。
declare -A module_filter_crate=()
if ((workspace)); then
  commands=("cargo nextest run --locked --workspace" "cargo test --locked --workspace --doc")
else
  while IFS= read -r crate; do
    [[ -n $crate ]] && commands+=("cargo nextest run --locked -p $crate")
    [[ -n $crate ]] && doctest_crates[$crate]=1
  done < <(sorted_keys crate_whole)

  while IFS= read -r crate; do
    [[ -n $crate ]] || continue
    [[ -z ${crate_whole[$crate]:-} ]] || continue
    # nextest 的 filterset：模組路徑用 regex 比對測試全名。同一 crate 的多個
    # 模組合成一條 -E（`test(/a/)|test(/b/)`），省掉每個模組一次 nextest 啟動。
    # 模組名稱已驗證只含 [A-Za-z0-9_:]，不會有注入問題。
    filter=
    while IFS= read -r module; do
      [[ -n $module ]] || continue
      if [[ -z $filter ]]; then
        filter="test(/$module/)"
      else
        filter+="|test(/$module/)"
      fi
    done < <(printf '%s' "${crate_modules[$crate]}" | sort -u)
    if [[ -n $filter ]]; then
      command="cargo nextest run --locked -p $crate -E '$filter'"
      commands+=("$command")
      module_filter_crate[$command]=$crate
    fi
    doctest_crates[$crate]=1
  done < <(sorted_keys crate_modules)

  while IFS= read -r crate; do
    [[ -n $crate ]] || continue
    [[ -z ${crate_whole[$crate]:-} ]] || continue
    while IFS= read -r test_name; do
      [[ -n $test_name ]] || continue
      commands+=("cargo nextest run --locked -p $crate --test $test_name")
    done < <(printf '%s' "${crate_tests[$crate]}" | sort -u)
    doctest_crates[$crate]=1
  done < <(sorted_keys crate_tests)

  # nextest 不跑 doctest，受影響的 crate 各補一條。放在最後，讓上面的
  # nextest 指令可以整段貼上。binary-only crate（沒有 lib target）跑
  # `cargo test --locked --doc` 會 exit 101，用 cargo metadata 判定後跳過。
  if ((${#doctest_crates[@]} > 0)); then
    query_doc_targets
  fi
  while IFS= read -r crate; do
    [[ -n $crate ]] || continue
    if ((doc_query_ok)) && [[ ${crate_has_doc[$crate]:-1} == 0 ]]; then
      doc_skipped+=("$crate")
    else
      commands+=("cargo test --locked -p $crate --doc")
    fi
  done < <(sorted_keys doctest_crates)
fi

echo '內圈建議，不是 gate；gate（checker／CI）一律跑完整 workspace。'
echo
echo '建議指令（nextest 跑單元＋整合，cargo test --locked --doc 補 doctest）：'
if ((${#commands[@]} == 0)); then
  if ((${#changed[@]} == 0)); then
    echo '  （無變更）'
  else
    echo '  （無，這次改動不影響 Rust 測試）'
  fi
else
  for command in "${commands[@]}"; do
    echo "  $command"
  done
fi
echo '理由：'
if ((${#reasons[@]} > 0)); then
  for reason in "${reasons[@]}"; do
    echo "  $reason"
  done
else
  echo '  （沒有變更的檔案）'
fi

if ((${#doc_skipped[@]} > 0)); then
  echo
  for crate in "${doc_skipped[@]}"; do
    echo "注意：$crate 沒有 lib target（binary-only），不補 doctest。"
  done
fi
if ((doc_query_done)) && ((doc_query_ok == 0)); then
  echo
  echo '注意：cargo metadata 查詢失敗，無法判斷 lib target，doctest 維持全部補上。'
  if [[ -n $doc_query_err ]]; then
    echo "  $doc_query_err"
  fi
fi

if ((installer_changed)); then
  echo
  echo '提醒：installer 改動要另外驗 doctor／安裝流程，Rust 測試不會覆蓋。'
fi

if ((do_run)); then
  echo
  echo '--run：執行上方內圈指令。這不是 gate；gate（checker／CI）要跑完整 workspace。'
  echo '（模組 filter 選不到測試（nextest exit 4）時會改用 -p <crate> 全跑，補回覆蓋。）'
  if ((${#commands[@]} == 0)); then
    echo '沒有需要執行的 Rust 測試。'
    exit 0
  fi
  declare -A fallback_seen=()
  fallback_crates=()
  for command in "${commands[@]}"; do
    echo "+ $command"
    # 用 bash 重新解析一次，讓 `-E 'test(/session::mixed/)'` 的引號生效。
    # command 只由已驗證的 crate／模組／測試名稱組成。
    status=0
    bash -c "$command" || status=$?
    if ((status == 0)); then
      continue
    fi
    # nextest 的 filterset 沒選到任何測試會 exit 4（「no tests were run」）。
    # 只有模組 filter 指令（登記在 module_filter_crate）才把 4 當「沒選到」，
    # 記下 crate，等整輪跑完再退回 crate 全跑，把漏掉的覆蓋補回來。
    # 其他非 0（exit 1、2、101…）與 cargo test --locked --doc 的 4 都照舊立刻中止。
    crate=${module_filter_crate[$command]:-}
    if ((status == 4)) && [[ -n $crate ]]; then
      echo "test-plan: 模組 filter 沒有符合的測試，改用 -p $crate 全跑：$command"
      if [[ -z ${crate_whole[$crate]:-} ]] && [[ -z ${fallback_seen[$crate]:-} ]]; then
        fallback_seen[$crate]=1
        fallback_crates+=("$crate")
      fi
      continue
    fi
    echo "test-plan: 指令失敗（exit $status）：$command" >&2
    exit "$status"
  done

  if ((${#fallback_crates[@]} > 0)); then
    for crate in "${fallback_crates[@]}"; do
      command="cargo nextest run --locked -p $crate"
      echo "+ $command"
      status=0
      bash -c "$command" || status=$?
      if ((status != 0)); then
        echo "test-plan: 指令失敗（exit $status）：$command" >&2
        exit "$status"
      fi
    done
  fi
fi
