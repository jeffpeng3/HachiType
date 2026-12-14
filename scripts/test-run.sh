#!/usr/bin/env bash
# test-run.sh：槽位＋背壓＋引擎令牌的 nextest 執行器。
#
# 取代 AGENTS.md 裡寫死的 NEXTEST_TEST_THREADS：-j 用 max(1, 0.9 × cores)，
# 引擎數另外由 ht_testdata::token 的 byte-range 令牌池限制（HT_TEST_TOKENS），
# 槽位鎖限制同時跑的重測試數量，跑之前對 /proc/loadavg 做一次背壓。
#
# 介面：
#   scripts/test-run.sh core        # cargo nextest run -p ht-core
#   scripts/test-run.sh engine      # cargo nextest run -p ht-engine
#   scripts/test-run.sh workspace   # cargo nextest run --workspace
#   scripts/test-run.sh -- <cargo nextest 參數…>
#                                   # 參數原樣傳給 cargo nextest run
#
# 行為：
#   1. 搶槽位：flock /tmp/opencode/test-slot.{0..N-1}.lock（非阻塞輪詢，
#      最多等 HT_TEST_WAIT 秒；槽位數預設 4，HT_TEST_SLOTS 可覆寫）。
#      沒有 flock 的環境（macOS）退回 mkdir 原子鎖。搶不到會印「等待槽位」
#      與已等秒數；逾時不跑，exit 1。
#   2. 背壓：跑之前讀 /proc/loadavg（非 Linux 跳過），load1 > cores × 1.2
#      → 等 5 秒再試，最多等 2 分鐘，之後照跑並印警告。
#   3. 執行緒（單一 run 的上限）：threads = max(1, 0.9 × cores)（20 核 → 18）。
#      ht-engine 整合測試每支 spawn 一個引擎子行程，但同時引擎數由令牌池
#      （HT_TEST_TOKENS）限制，不再靠砍執行緒；HT_TEST_THREADS 可覆寫。
#      引擎令牌由測試自己在 spawn 前取得、結束立刻釋放，crash 時由作業
#      系統釋放。
#   4. 匯出 HT_TEST_TOKENS = max(2, 1.5 × cores)（20 核 → 30；已設定則
#      沿用）。這是所有 run 共用的總量上限：單 run 最多 0.9 × cores 顆，
#      兩個 run 並行才逼近 1.5 × cores。一律設定 CARGO_BUILD_JOBS=6，並
#      把實際使用的參數印出來。
#   5. 結束（含失敗、訊號中斷）釋放槽位；flock 鎖隨行程結束自動釋放，
#      另加 trap 確保 mkdir 鎖也清掉。
#
# 診斷訊息一律走 stderr；cargo 的 stdout/stderr 原樣轉發，輸出格式不變。
# 為什麼不用 load 動態縮 -j（會震盪）見 docs/port/testing.md。
set -euo pipefail

usage() {
  cat <<'EOF'
用法：scripts/test-run.sh <core|engine|workspace>
      scripts/test-run.sh -- <cargo nextest 參數…>

  core       cargo nextest run -p ht-core
  engine     cargo nextest run -p ht-engine
  workspace  cargo nextest run --workspace
  -- <args>  參數原樣傳給 cargo nextest run
             （例：-- -p ht-core -E 'test(/session::mixed/)'）

環境變數：
  HT_TEST_SLOTS    槽位數，預設 4（限制同時跑的重測試數）
  HT_TEST_WAIT     等槽位上限秒數，預設 600；逾時不跑，exit 1
  HT_TEST_THREADS  覆寫執行緒數（跳過公式，須為 ≥ 1 的整數）
  HT_TEST_TOKENS   同時引擎數，預設 max(2, 1.5 × cores)；
                   未設定時由本腳本算好並匯出給測試（多 run 共用同一個池）

CARGO_BUILD_JOBS 一律設 6。診斷訊息走 stderr，cargo 輸出原樣轉發。
EOF
}

die() {
  echo "test-run: $*" >&2
  exit 2
}

# ---------- 參數解析 ----------
mode=
args=()
while (($# > 0)); do
  case "$1" in
    core|engine|workspace)
      [[ -z $mode ]] || die "重複的模式：$1"
      mode=$1
      shift
      ;;
    --)
      shift
      ((${#@} > 0)) || die "-- 之後沒有參數"
      args=("$@")
      break
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "未知參數：$1（預期 core、engine、workspace 或 --）"
      ;;
  esac
done
[[ -n $mode || ${#args[@]} -gt 0 ]] || { usage >&2; exit 2; }

# ---------- 環境變數驗證 ----------
slots=${HT_TEST_SLOTS:-4}
wait_secs=${HT_TEST_WAIT:-600}
threads_override=${HT_TEST_THREADS:-}

[[ $slots =~ ^[1-9][0-9]*$ ]] || die "HT_TEST_SLOTS 須為 ≥ 1 的整數（目前 '$slots'）"
[[ $wait_secs =~ ^[0-9]+$ ]] || die "HT_TEST_WAIT 須為非負整數（目前 '$wait_secs'）"
if [[ -n $threads_override ]]; then
  [[ $threads_override =~ ^[1-9][0-9]*$ ]] || die "HT_TEST_THREADS 須為 ≥ 1 的整數（目前 '$threads_override'）"
fi

# ---------- 核心數與執行緒公式 ----------
detect_cores() {
  local n=""
  if command -v nproc >/dev/null 2>&1; then
    n=$(nproc 2>/dev/null || true)
  fi
  if [[ ! $n =~ ^[1-9][0-9]*$ ]] && command -v getconf >/dev/null 2>&1; then
    n=$(getconf _NPROCESSORS_ONLN 2>/dev/null || true)
  fi
  if [[ ! $n =~ ^[1-9][0-9]*$ ]] && command -v sysctl >/dev/null 2>&1; then
    n=$(sysctl -n hw.ncpu 2>/dev/null || true)
  fi
  [[ $n =~ ^[1-9][0-9]*$ ]] || return 1
  printf '%s' "$n"
}

cores=$(detect_cores) || die "偵測不到核心數（nproc／getconf／sysctl 都不可用）"

case "$mode" in
  core)
    cargo_args=(run --locked -p ht-core)
    desc=core
    ;;
  engine)
    cargo_args=(run --locked -p ht-engine)
    desc=engine
    ;;
  workspace)
    cargo_args=(run --locked --workspace)
    desc=workspace
    ;;
  *)
    cargo_args=(run --locked "${args[@]}")
    desc='自訂（--）'
    ;;
esac

threads=$(( cores * 9 / 10 ))
(( threads >= 1 )) || threads=1
formula="max(1, 0.9 × cores) = max(1, $(( cores * 9 / 10 ))) = $threads"
if [[ -n $threads_override ]]; then
  threads=$threads_override
  formula="HT_TEST_THREADS 覆寫"
fi

# 同時引擎數由令牌池限制（ht_testdata::token），-j 不必再為引擎折半。
default_tokens=$(( cores * 15 / 10 ))
(( default_tokens >= 2 )) || default_tokens=2
if [[ -n ${HT_TEST_TOKENS:-} ]]; then
  [[ $HT_TEST_TOKENS =~ ^[1-9][0-9]*$ ]] || die "HT_TEST_TOKENS 須為 ≥ 1 的整數（目前 '$HT_TEST_TOKENS'）"
  tokens=$HT_TEST_TOKENS
  tokens_note="HT_TEST_TOKENS 覆寫"
else
  tokens=$default_tokens
  tokens_note="1.5 × cores = $default_tokens"
fi

echo "test-run: mode=$desc slots=$slots（HT_TEST_SLOTS，預設 4）cores=$cores → threads=$threads（$formula）" >&2
echo "test-run: 同時引擎數 HT_TEST_TOKENS=$tokens（$tokens_note；令牌池限制，crash 由 OS 釋放）" >&2
echo "test-run: CARGO_BUILD_JOBS=6（固定）；等槽位上限 ${wait_secs}s（HT_TEST_WAIT，預設 600）" >&2

# ---------- 槽位 ----------
SLOT_DIR=/tmp/opencode
SLOT_KIND=flock
if ! command -v flock >/dev/null 2>&1; then
  SLOT_KIND='mkdir'
fi
mkdir -p "$SLOT_DIR" || die "無法建立槽位目錄 $SLOT_DIR"

SLOT_HELD_FLOCK=0
SLOT_HELD_DIR=

# flock 路徑：逐個槽位非阻塞試，拿到就留著 fd 9（行程結束自動釋放）。
try_flock_slot() {
  local i lock
  for ((i = 0; i < slots; i++)); do
    lock="$SLOT_DIR/test-slot.$i.lock"
    if exec 9>"$lock" && flock -n 9; then
      SLOT_HELD_FLOCK=1
      return 0
    fi
    # 注意：不可加 2>/dev/null。沒有命令的 exec，其重導向會永久套用到
    # 目前的 shell，會把後續所有 stderr 訊息吞掉。
    exec 9>&-
  done
  return 1
}

# mkdir 路徑（macOS 沒有 flock）：mkdir 是原子操作。鎖目錄內記 pid，
# 發現持有者已死就視為殘鎖，清掉重試。
try_mkdir_slot() {
  local i d owner
  for ((i = 0; i < slots; i++)); do
    d="$SLOT_DIR/test-slot.$i.lock.d"
    if mkdir "$d" 2>/dev/null; then
      printf '%s' "$$" >"$d/owner"
      SLOT_HELD_DIR=$d
      return 0
    fi
    if [[ -s $d/owner ]]; then
      owner=$(<"$d/owner") || owner=
      if [[ $owner =~ ^[1-9][0-9]*$ ]] && ! kill -0 "$owner" 2>/dev/null; then
        rm -rf "$d"
        if mkdir "$d" 2>/dev/null; then
          printf '%s' "$$" >"$d/owner"
          SLOT_HELD_DIR=$d
          return 0
        fi
      fi
    fi
  done
  return 1
}

acquire_slot() {
  local waited=0
  while :; do
    if [[ $SLOT_KIND == flock ]]; then
      if try_flock_slot; then return 0; fi
    else
      if try_mkdir_slot; then return 0; fi
    fi
    if (( waited >= wait_secs )); then
      echo "test-run: 等待槽位逾時（已等 ${waited}s，HT_TEST_WAIT=$wait_secs；槽位 0..$((slots - 1)) 全忙），不執行" >&2
      exit 1
    fi
    echo "test-run: 等待槽位（槽位 0..$((slots - 1)) 全忙，${SLOT_KIND} 鎖），已等 ${waited}s / ${wait_secs}s" >&2
    sleep 2
    waited=$((waited + 2))
  done
}

release_slot() {
  if (( SLOT_HELD_FLOCK )); then
    exec 9>&-
    SLOT_HELD_FLOCK=0
  fi
  if [[ -n $SLOT_HELD_DIR ]]; then
    rm -rf "$SLOT_HELD_DIR"
    SLOT_HELD_DIR=
  fi
}

# 正常結束、失敗、訊號中斷都釋放槽位。flock 鎖隨行程結束本來就會釋放，
# 這裡明確關 fd；mkdir 鎖則必須手動清。
trap release_slot EXIT
trap 'release_slot; exit 130' INT
trap 'release_slot; exit 143' TERM

echo "test-run: 搶槽位（$SLOT_KIND，$SLOT_DIR/test-slot.*）…" >&2
acquire_slot
echo "test-run: 已取得槽位（$SLOT_KIND）" >&2

# ---------- 背壓 ----------
backpressure() {
  if [[ ! -r /proc/loadavg ]]; then
    echo 'test-run: 背壓：讀不到 /proc/loadavg（非 Linux？），跳過' >&2
    return 0
  fi
  local threshold waited=0 load1
  threshold=$(awk -v c="$cores" 'BEGIN { printf "%.1f", c * 1.2 }')
  while :; do
    load1=$(awk '{ print $1 }' /proc/loadavg)
    if awk -v l="$load1" -v t="$threshold" 'BEGIN { if (l + 0 > t + 0) exit 1; exit 0 }'; then
      return 0
    fi
    if (( waited >= 120 )); then
      echo "test-run: 背壓：警告，load1 $load1 仍超過門檻 $threshold（$cores 核 × 1.2），已等 120s，照跑" >&2
      return 0
    fi
    echo "test-run: 背壓：load1 $load1 超過門檻 $threshold（$cores 核 × 1.2），等 5 秒再試（${waited}s/120s）" >&2
    sleep 5
    waited=$((waited + 5))
  done
}

backpressure

# ---------- 執行 ----------
# fd 9 是槽位鎖：明確關掉，避免 cargo 與它的子行程繼承後讓殘留子行程
# 扣著鎖不放。
export CARGO_BUILD_JOBS=6
export NEXTEST_TEST_THREADS="$threads"
export HT_TEST_TOKENS="$tokens"
echo "test-run: + cargo nextest ${cargo_args[*]}（NEXTEST_TEST_THREADS=$threads，HT_TEST_TOKENS=$tokens，CARGO_BUILD_JOBS=6）" >&2
if (( SLOT_HELD_FLOCK )); then
  cargo nextest "${cargo_args[@]}" 9>&-
else
  cargo nextest "${cargo_args[@]}"
fi