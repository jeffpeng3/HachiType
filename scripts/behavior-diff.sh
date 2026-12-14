#!/usr/bin/env bash
# 用同一份 compose 語料跑兩顆引擎，逐鍵比對 replay 的五個欄位。
#
#   scripts/behavior-diff.sh [選項] <base-engine-bin> <head-engine-bin>
#
# 預設跑兩組，分別統計、分別指定白名單：
#   neural off  基準組，沿用原本的 --expect。
#   neural on   以 HT_REPLAY_NEURAL=on 讓 replay 對引擎送 --neural on。
#
# 選項：
#   --data <dir>            引擎資料目錄；預設 HT_TESTDATA，其次 HT_DATA。
#   --corpus <file>         語料；預設 crates/ht-engine/tests/corpus/compose.txt。
#   --expect <file>         neural off 組的白名單，一行一項：name || key-index。
#   --expect-neural <file>  neural on 組的白名單，語法同上。
#                           key-index 是該案例的第幾個事件（0 起算）；`*` 表示全部。
#                           兩份白名單互不影響，一行只作用於它所屬的組別。
#   --only-neural           只跑 neural on 組，跳過 neural off。
#   --only-off              只跑 neural off 組，跳過 neural on。
#   --mode <mode>           mixed、zh 或 ja；預設 mixed。
#
# 環境變數：
#   HT_REPLAY_BIN          已建好的 replay 執行檔；沒給時用 cargo run 建置並執行。
#   CARGO                  cargo 執行檔；預設 cargo。
#   HT_DIFF_TIMEOUT        neural off 單次 replay 的秒數上限；預設 1800，0 表示不限。
#   HT_NEURAL_DIFF_TIMEOUT neural on 單次 replay 的秒數上限；預設 7200，0 表示不限。
#   HT_NEURAL_PROBE_TIMEOUT neural 模型檢查的秒數上限；預設 300，0 表示不限。
#
# neural on 的模型檢查：
#   執行前用 replay + head 引擎跑一個小案例，確認 HT_REPLAY_NEURAL=on 真的送成
#   引擎的 `--neural on`（log 出現「選字 neural」），且 Jinen 模型與 tokenizer
#   真的載入。資料包缺模型或 tokenizer 時不靜默退回統計轉換，而是印出引擎回報
#   的缺檔原因，並以 2 結束。neural off 組不需要模型，--only-off 不觸發檢查。
#
# 輸出（每組各一份）：
#   group: neural off|on
#   SAME       五個欄位完全一致（只計數）
#   FIXED      有差異，且在該組白名單內（印舊值、新值）
#   REGRESSED  有差異且不在該組白名單（印舊值、新值），腳本以 1 結束
#
# replay 的每一行只含 key、preedit、cursor、segments、committed，因此逐行
# 字串相等就等於五個欄位相等；`{"case":"..."}` 只是分段標記，不列入統計。
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
CORPUS="$ROOT/crates/ht-engine/tests/corpus/compose.txt"
DATA=${HT_TESTDATA:-${HT_DATA:-}}
MODE=mixed
EXPECT_OFF=
EXPECT_NEURAL=
ONLY=
BASE=
HEAD=

usage() {
  awk 'NR > 1 && /^set -euo pipefail$/ { exit } NR > 1 { sub(/^# ?/, ""); print }' "${BASH_SOURCE[0]}"
}

fail() {
  printf 'behavior-diff: %s\n' "$*" >&2
  exit 2
}

trim() {
  local value=$1
  value=${value#"${value%%[![:space:]]*}"}
  value=${value%"${value##*[![:space:]]}"}
  printf '%s' "$value"
}

resolve_file() {
  local value=$1
  local dir
  dir=$(dirname -- "$value")
  local base
  base=$(basename -- "$value")
  (cd "$dir" && printf '%s/%s\n' "$PWD" "$base")
}

resolve_engine() {
  local value=$1
  if [[ $value != */* ]]; then
    local found
    found=$(command -v -- "$value" || true)
    [[ -n $found ]] || fail "找不到引擎執行檔：$value"
    value=$found
  fi
  resolve_file "$value"
}

while (($#)); do
  case $1 in
    --data)
      [[ $# -ge 2 ]] || fail "--data 需要目錄"
      DATA=$2
      shift 2
      ;;
    --corpus)
      [[ $# -ge 2 ]] || fail "--corpus 需要檔案"
      CORPUS=$2
      shift 2
      ;;
    --expect)
      [[ $# -ge 2 ]] || fail "--expect 需要檔案"
      EXPECT_OFF=$2
      shift 2
      ;;
    --expect-neural)
      [[ $# -ge 2 ]] || fail "--expect-neural 需要檔案"
      EXPECT_NEURAL=$2
      shift 2
      ;;
    --only-neural)
      [[ -z $ONLY || $ONLY == neural ]] || fail "--only-neural 與 --only-off 不能同時使用"
      ONLY=neural
      shift
      ;;
    --only-off)
      [[ -z $ONLY || $ONLY == off ]] || fail "--only-neural 與 --only-off 不能同時使用"
      ONLY=off
      shift
      ;;
    --mode)
      [[ $# -ge 2 ]] || fail "--mode 需要 mixed、zh 或 ja"
      MODE=$2
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      while (($#)); do
        if [[ -z $BASE ]]; then BASE=$1; elif [[ -z $HEAD ]]; then HEAD=$1; else fail "多餘的參數：$1"; fi
        shift
      done
      ;;
    -*)
      fail "未知選項：$1"
      ;;
    *)
      if [[ -z $BASE ]]; then
        BASE=$1
      elif [[ -z $HEAD ]]; then
        HEAD=$1
      else
        fail "多餘的參數：$1"
      fi
      shift
      ;;
  esac
done

[[ -n $BASE && -n $HEAD ]] || { usage >&2; exit 2; }
[[ $MODE == mixed || $MODE == zh || $MODE == ja ]] || fail "--mode 只接受 mixed、zh、ja"
[[ -n $DATA ]] || fail "缺少資料目錄：設 HT_TESTDATA／HT_DATA 或給 --data"
[[ -d $DATA ]] || fail "資料目錄不存在：$DATA"
[[ -f $CORPUS ]] || fail "語料不存在：$CORPUS"

BASE=$(resolve_engine "$BASE")
HEAD=$(resolve_engine "$HEAD")
[[ -x $BASE ]] || fail "base 引擎不可執行：$BASE"
[[ -x $HEAD ]] || fail "head 引擎不可執行：$HEAD"
DATA=$(resolve_file "$DATA")
CORPUS=$(resolve_file "$CORPUS")

check_expect_file() {
  local file=$1
  local label=$2
  local line_no=0
  local line name index
  while IFS= read -r line || [[ -n $line ]]; do
    line_no=$((line_no + 1))
    line=$(trim "$line")
    [[ -z $line || $line == \#* ]] && continue
    [[ $line == *'||'* ]] || fail "$label 第 $line_no 行缺少 '||'：$line"
    name=$(trim "${line%%||*}")
    [[ -n $name ]] || fail "$label 第 $line_no 行缺少案例名稱"
    index=$(trim "${line#*||}")
    case $index in
      '*' ) ;;
      '' ) fail "$label 第 $line_no 行缺少 key-index" ;;
      *[!0-9]* ) fail "$label 第 $line_no 行的 key-index 不是整數或 '*'：$index" ;;
    esac
  done < "$file"
}

if [[ -n $EXPECT_OFF ]]; then
  [[ -f $EXPECT_OFF ]] || fail "--expect 檔不存在：$EXPECT_OFF"
  EXPECT_OFF=$(resolve_file "$EXPECT_OFF")
  check_expect_file "$EXPECT_OFF" "expect"
fi
if [[ -n $EXPECT_NEURAL ]]; then
  [[ -f $EXPECT_NEURAL ]] || fail "--expect-neural 檔不存在：$EXPECT_NEURAL"
  EXPECT_NEURAL=$(resolve_file "$EXPECT_NEURAL")
  check_expect_file "$EXPECT_NEURAL" "expect-neural"
fi

CARGO_BIN=${CARGO:-cargo}
REPLAY=${HT_REPLAY_BIN:-}
if [[ -n $REPLAY ]]; then
  REPLAY=$(resolve_engine "$REPLAY")
  [[ -x $REPLAY ]] || fail "HT_REPLAY_BIN 不可執行：$REPLAY"
else
  command -v "$CARGO_BIN" >/dev/null 2>&1 || fail "找不到 cargo：$CARGO_BIN"
fi

TMP=$(mktemp -d "${TMPDIR:-/tmp}/ht-behavior-diff.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

run_side() {
  local engine=$1
  local output=$2
  local neural=$3
  local seconds=$4
  local -a command
  local -a envs=(HT_ENGINE_BIN="$engine" HT_REPLAY_NEURAL="$neural")
  # neural on 時清掉 HT_JINEN，避免使用者環境的 HT_JINEN=off 讓引擎靜默退回統計轉換。
  if [[ $neural == on ]]; then
    envs+=(HT_JINEN=)
  fi
  if [[ -n $REPLAY ]]; then
    command=("$REPLAY" --data "$DATA" --mode "$MODE" --script "$CORPUS")
  else
    command=("$CARGO_BIN" run --locked --quiet -p ht-engine --example replay -- \
      --data "$DATA" --mode "$MODE" --script "$CORPUS")
  fi
  if [[ $seconds != 0 ]] && command -v timeout >/dev/null 2>&1; then
    # timeout 放在 cargo 前面：它會對整個 process group 送訊號，子引擎不會留著。
    if ! (cd "$ROOT" && env "${envs[@]}" timeout "$seconds" "${command[@]}" > "$output"); then
      fail "replay 失敗（引擎 $engine，neural $neural）；見上方 replay／引擎錯誤"
    fi
  else
    if ! (cd "$ROOT" && env "${envs[@]}" "${command[@]}" > "$output"); then
      fail "replay 失敗（引擎 $engine，neural $neural）；見上方 replay／引擎錯誤"
    fi
  fi
}

# 用 head 引擎實際跑一個小案例，同時確認兩件事：
#   1. replay 真的把 HT_REPLAY_NEURAL=on 傳成引擎的 `--neural on`
#      （引擎 log 應回報「選字 neural」）。
#   2. Jinen 模型與 tokenizer 真的載入，沒有靜默退回統計轉換。
# 只檢查檔案存在不夠：引擎載入失敗時仍會啟動，輸出看起來完全正常。
probe_neural() {
  local script="$TMP/neural-probe.txt"
  local log="$TMP/neural-probe.log"
  local seconds=${HT_NEURAL_PROBE_TIMEOUT:-300}
  local status=0
  local -a command
  printf 'neural-probe | a\n' > "$script"
  if [[ -n $REPLAY ]]; then
    command=("$REPLAY" --data "$DATA" --mode ja --script "$script")
  else
    command=("$CARGO_BIN" run --locked --quiet -p ht-engine --example replay -- \
      --data "$DATA" --mode ja --script "$script")
  fi
  if [[ $seconds != 0 ]] && command -v timeout >/dev/null 2>&1; then
    (cd "$ROOT" && HT_ENGINE_BIN="$HEAD" HT_REPLAY_NEURAL=on HT_JINEN='' \
      HT_ENGINE_LOG=info timeout "$seconds" "${command[@]}" \
      >/dev/null 2>"$log") || status=$?
  else
    (cd "$ROOT" && HT_ENGINE_BIN="$HEAD" HT_REPLAY_NEURAL=on HT_JINEN='' \
      HT_ENGINE_LOG=info "${command[@]}" \
      >/dev/null 2>"$log") || status=$?
  fi
  if [[ $status == 124 ]]; then
    fail "neural on 無法執行：檢查模型載入超過 ${seconds}s（HT_NEURAL_PROBE_TIMEOUT）"
  fi
  if ! grep -q '選字 neural' "$log"; then
    if grep -q '選字 statistical' "$log"; then
      fail "neural on 無法執行：replay 沒有把 HT_REPLAY_NEURAL=on 傳成 --neural on（引擎回報選字 statistical）"
    fi
    fail "neural on 無法執行：引擎沒有回報選字 neural（exit $status）"
  fi
  if grep -q '已載入 Jinen' "$log"; then
    return 0
  fi
  local reason
  reason=$(grep -E '找不到 Jinen|Jinen 不可用|載入 .* 失敗' "$log" | tail -n 1 \
    | sed 's/^.*\][[:space:]]*//' || true)
  fail "neural on 無法執行：${reason:-引擎未回報 Jinen 載入結果（exit $status）}"
}

# 白名單查詢：檔案不大，逐行掃描即可，避免依賴 Bash 4 的關聯陣列。
is_expected() {
  local expect=$1
  local want_name=$2
  local want_index=$3
  [[ -n $expect ]] || return 1
  local line name index
  while IFS= read -r line || [[ -n $line ]]; do
    line=$(trim "$line")
    [[ -z $line || $line == \#* ]] && continue
    name=$(trim "${line%%||*}")
    index=$(trim "${line#*||}")
    if [[ $name == "$want_name" && ($index == "$want_index" || $index == '*') ]]; then
      return 0
    fi
  done < "$expect"
  return 1
}

case_of_line() {
  local line=$1
  if [[ $line =~ ^\{\"case\":\"(.*)\"\}$ ]]; then
    printf '%s' "${BASH_REMATCH[1]}"
    return 0
  fi
  return 1
}

ANY_REGRESSED=0

run_group() {
  local slug=$1
  local label=$2
  local neural=$3
  local expect=$4
  local seconds=$5
  local base_file="$TMP/$slug-base.jsonl"
  local head_file="$TMP/$slug-head.jsonl"

  run_side "$BASE" "$base_file" "$neural" "$seconds"
  run_side "$HEAD" "$head_file" "$neural" "$seconds"

  exec 3< "$base_file"
  exec 4< "$head_file"

  local same=0
  local fixed=0
  local regressed=0
  local cases=0
  local done_seen=0
  local case_name=''
  local key_index=0
  local base_line head_line base_ok head_ok base_case head_case

  printf 'group: %s\n' "$label"

  while true; do
    base_line=
    head_line=
    base_ok=1
    head_ok=1
    IFS= read -r base_line <&3 || base_ok=0
    IFS= read -r head_line <&4 || head_ok=0

    if [[ $base_ok == 0 && $head_ok == 0 ]]; then
      break
    fi
    if [[ $base_ok == 0 || $head_ok == 0 ]]; then
      fail "兩邊輸出行數不同（base=$base_ok head=$head_ok，案例 ${case_name:-<未開始>} 第 $key_index 個事件）"
    fi

    base_case=$(case_of_line "$base_line" || true)
    head_case=$(case_of_line "$head_line" || true)
    if [[ -n $base_case || -n $head_case ]]; then
      if [[ -z $base_case || -z $head_case || $base_case != "$head_case" ]]; then
        fail "案例標記不同：base=${base_case:-<無>} head=${head_case:-<無>}"
      fi
      case_name=$base_case
      key_index=0
      cases=$((cases + 1))
      continue
    fi

    if [[ $base_line == '{"done":true}' || $head_line == '{"done":true}' ]]; then
      [[ $base_line == '{"done":true}' && $head_line == '{"done":true}' ]] \
        || fail "done 標記不同：base=$base_line head=$head_line"
      done_seen=1
      continue
    fi

    if [[ -z $case_name ]]; then
      fail "key 行出現在任何案例標記之前：$base_line"
    fi

    if [[ $base_line == "$head_line" ]]; then
      same=$((same + 1))
    elif is_expected "$expect" "$case_name" "$key_index"; then
      fixed=$((fixed + 1))
      printf 'FIXED %s || %s\n' "$case_name" "$key_index"
      printf '  base: %s\n' "$base_line"
      printf '  head: %s\n' "$head_line"
    else
      regressed=$((regressed + 1))
      printf 'REGRESSED %s || %s\n' "$case_name" "$key_index"
      printf '  base: %s\n' "$base_line"
      printf '  head: %s\n' "$head_line"
    fi
    key_index=$((key_index + 1))
  done

  exec 3<&-
  exec 4<&-

  [[ $done_seen == 1 ]] || fail "replay 輸出沒有 {\"done\":true}（$label）"
  [[ $cases -gt 0 ]] || fail "語料沒有任何案例（$label）"

  printf 'cases: %d\n' "$cases"
  printf 'keys: %d\n' "$((same + fixed + regressed))"
  printf 'SAME: %d\n' "$same"
  printf 'FIXED: %d\n' "$fixed"
  printf 'REGRESSED: %d\n' "$regressed"

  if [[ $regressed -gt 0 ]]; then
    ANY_REGRESSED=1
  fi
}

if [[ $ONLY != off ]]; then
  probe_neural
fi

if [[ $ONLY != neural ]]; then
  run_group off "neural off" off "$EXPECT_OFF" "${HT_DIFF_TIMEOUT:-1800}"
fi

if [[ $ONLY != off ]]; then
  run_group on "neural on" on "$EXPECT_NEURAL" "${HT_NEURAL_DIFF_TIMEOUT:-7200}"
fi

if [[ $ANY_REGRESSED == 1 ]]; then
  exit 1
fi
exit 0
