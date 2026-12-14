#!/usr/bin/env bash
# 確認「真實資料測試」真的執行，而不是全部被過濾或跳過。
#
# 用法：
#   scripts/check-real-data-tests.sh [nextest 參數…]
#   scripts/check-real-data-tests.sh --from-log <nextest 完整輸出> [nextest 參數…]
#
# 只跑檔名含 `_data`／`real_` 的測試 binary（nextest 的 binary id），要求
# 清單與執行數都大於 0；測試失敗同樣讓腳本失敗。CI 的 linux job 會在
# `HT_REQUIRE_DATA=1` 與解開後的 `HT_TESTDATA` 下呼叫這支腳本，缺資料時
# 測試自己 panic，這裡再補上「0 條執行也算失敗」的檢查。
# `--from-log` 是給 CI 用的零成本版本：不再自己跑一輪 nextest，而是掃
# `verify-data-bundle-tests.sh` 留下的完整輸出（`NEXTEST_LOG`），逐條比對
# 清單裡的測試是否都有 PASS 行。同一批測試在 4 核 runner 上重跑要 222 秒
# （v0.4.2 run 48832513483，119 支），掃 log 只要幾毫秒。
#
# 額外參數（例如 `--features dev --partition slice:1/2`）的處理分兩種：
# - 自己跑一輪（沒有 `--from-log`）：參數同時交給 `nextest list` 與
#   `nextest run`，兩邊用同一個 `-E` 與同一組參數，選到的自然是同一批。
# - `--from-log`：參數必須與 CI 的 Test 步**完全一致**（含 `--features dev`
#   與 `--partition`）。那一輪是「全 workspace＋參數」（測試步驟沒有 `-E`），
#   而 nextest 的 slice partition 是對「這次篩選之後的集合」再切，所以不能把
#   `--partition` 交給帶 `-E` 的 list（那會切 119 條那份子集；實測
#   slice:1/2 與 CI 實際跑的 15 條不一致）。這裡改成列兩份：真實資料測試
#   （`-E`，不帶參數）與這一輪範圍（與 Test 步相同的參數，不帶 `-E`），
#   交集才是本輪該跑的真實資料測試。少帶 `--features dev` 也會錯位：測試步驟
#   的集合是 2640 支（帶 dev），只列 2609 支會讓 slice 索引整體偏移，兩邊的
#   slice 對不上（checker 實測：真的跑 slice 1/2、2/2 都會變成全部「沒執行
#   證據」）。`nextest list` 與 `nextest run` 在參數相同時選到的測試相同
#   （`-p ht-data --partition slice:1/2` 實測 50 對 50，逐條一致）。
#
# 只驗證「有執行且成功」，不防偽造：log 是同一輪 nextest 的原始輸出，這裡
# 只確認本輪該跑的真實資料測試都留下 PASS 行（`FAIL`／`TIMEOUT`／`ABORT`／
# `SIGSEGV` 等失敗狀態會指名並判紅，`LEAK` 視為已通過但印警告）。有人手動
# 把 119 行 PASS 貼進 log 這種情況擋不了，也不在守門範圍內。
#
# 需要的工具：cargo、cargo-nextest、python3。
set -euo pipefail

usage() {
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
}

if [[ ${1:-} == -h || ${1:-} == --help ]]; then
    usage
    exit 0
fi

from_log=
nextest_args=()
while [[ $# -gt 0 ]]; do
    case $1 in
        --from-log)
            from_log=${2:-}
            if [[ -z ${from_log} ]]; then
                echo "--from-log 需要 nextest 輸出的檔案路徑" >&2
                exit 2
            fi
            shift 2
            ;;
        *)
            nextest_args+=("$1")
            shift
            ;;
    esac
done

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
filter='binary(/_data/) + binary(/real_/)'

list_json=$(mktemp)
scope_json=
run_log=$(mktemp)
cleanup() {
    rm -f "${list_json}" "${run_log}"
    if [[ -n ${scope_json} ]]; then
        rm -f "${scope_json}"
    fi
}
trap cleanup EXIT

cd "${repo_root}"

echo "列出真實資料測試：-E ${filter}"
# 自己跑的那條路把額外參數一起給 list：清單與 `nextest run` 的範圍一致。
# `--from-log` 的清單不帶參數，範圍另外列（見 scope_json）。
list_args=(--workspace --message-format json -E "${filter}")
if [[ -z ${from_log} ]]; then
    list_args+=("${nextest_args[@]}")
fi
if ! cargo nextest list --locked "${list_args[@]}" >"${list_json}"; then
    echo "::error::列出真實資料測試失敗" >&2
    exit 1
fi

# CI 路徑：測試步驟的參數（`--features dev --partition slice:N/2`，與 Test 步
# 一字不差）原樣交給「不帶 -E」的 list，就是這一輪實際會跑的測試集合；與上面
# 的真實資料測試取交集，才是本輪該跑、必須在 log 裡留下 PASS 行的那一批。
if [[ -n ${from_log} ]]; then
    scope_json=$(mktemp)
    if ! cargo nextest list --locked --workspace --message-format json "${nextest_args[@]}" >"${scope_json}"; then
        echo "::error::列出本輪測試範圍失敗（參數：${nextest_args[*]:-無}）" >&2
        exit 1
    fi
fi

listed=$(python3 - "${list_json}" "${scope_json}" <<'PY'
import json
import sys


def matches(path):
    with open(path, encoding="utf-8") as handle:
        data = json.load(handle)
    # --partition／--filter-expr 會用 filter-match 標記這條測試是否在本次範圍內；
    # 只看 test-count 會把另一邊的測試算進來。
    return {
        (suite, name)
        for suite, info in data.get("rust-suites", {}).items()
        for name, case in info.get("testcases", {}).items()
        if case.get("filter-match", {}).get("status") == "matches"
    }


expected = matches(sys.argv[1])
if sys.argv[2]:
    expected &= matches(sys.argv[2])
print(len(expected))
PY
)
if [[ -z ${listed} || ${listed} -eq 0 ]]; then
    echo "::error::找不到任何真實資料測試（檔名含 _data／real_）" >&2
    exit 1
fi
echo "真實資料測試清單：${listed} 條"

# CI 路徑：不重跑，直接掃全量那一輪留下的輸出，逐條確認本輪該跑的測試都有 PASS 行
# （失敗狀態會指名判紅；只驗證有執行且成功，不防偽造）。
if [[ -n ${from_log} ]]; then
    if [[ ! -s ${from_log} ]]; then
        echo "::error::找不到 nextest 全量輸出（${from_log}）；無法確認真實資料測試跑過" >&2
        exit 1
    fi
    python3 - "${list_json}" "${scope_json}" "${from_log}" <<'PY'
import json
import re
import sys

list_path, scope_path, log_path = sys.argv[1], sys.argv[2], sys.argv[3]


def matches(path):
    with open(path, encoding="utf-8") as handle:
        data = json.load(handle)
    return {
        (suite, name)
        for suite, info in data.get("rust-suites", {}).items()
        for name, case in info.get("testcases", {}).items()
        if case.get("filter-match", {}).get("status") == "matches"
    }


expected = matches(list_path) & matches(scope_path)

ansi = re.compile(r"\x1b\[[0-9;]*m")
result = re.compile(
    r"^\s*(?:TRY \d+ )?(PASS|FAIL|LEAK|TIMEOUT|ABORT|SIGSEGV|SIGBUS|SIGILL|SIGFPE)\s+"
    r"\[[^\]]*\]\s+\(\s*\d+/\d+\)\s+(\S+)\s+(\S+)"
)

passed = set()
leaked = set()
failed = {}
with open(log_path, encoding="utf-8", errors="replace") as handle:
    for line in handle:
        match = result.match(ansi.sub("", line))
        if not match:
            continue
        status, suite, name = match.group(1), match.group(2), match.group(3)
        if status == "PASS":
            passed.add((suite, name))
        elif status == "LEAK":
            leaked.add((suite, name))
        else:
            failed[(suite, name)] = status

bad = sorted((suite, name) for suite, name in expected if (suite, name) in failed)
missing = sorted(expected - passed - leaked)
if bad:
    for suite, name in bad[:20]:
        print(
            f"::error::真實資料測試失敗（{failed[(suite, name)]}）：{suite} {name}",
            file=sys.stderr,
        )
    print(f"::error::{len(bad)} 條真實資料測試沒有通過", file=sys.stderr)
    sys.exit(1)
if missing:
    for suite, name in missing[:20]:
        print(f"::error::真實資料測試沒有出現在 nextest 輸出：{suite} {name}", file=sys.stderr)
    print(
        f"::error::{len(missing)}/{len(expected)} 條真實資料測試沒有執行證據",
        file=sys.stderr,
    )
    sys.exit(1)
warned = sorted(expected & leaked)
if warned:
    for suite, name in warned[:20]:
        print(f"::warning::真實資料測試有 LEAK（視為已通過）：{suite} {name}")
    print(f"::warning::{len(warned)} 條真實資料測試回報 LEAK", file=sys.stderr)
print(f"真實資料測試執行數：{len(expected)}（清單 {len(expected)} 條，掃 {log_path}）")
PY
    exit $?
fi

# nextest 的 human 輸出留給 CI log；同時保存一份用來讀 Summary。
set +e
cargo nextest run --locked --workspace --no-fail-fast --color never -E "${filter}" "${nextest_args[@]}" 2>&1 | tee "${run_log}"
status=${PIPESTATUS[0]}
set -e

if [[ ${status} -ne 0 ]]; then
    echo "::error::真實資料測試失敗（nextest 結束碼 ${status}）" >&2
    exit "${status}"
fi

run=$(grep -oE '[0-9]+ tests? run' "${run_log}" | tail -n 1 | grep -oE '^[0-9]+' || true)
if [[ -z ${run} ]]; then
    echo "::error::nextest 輸出找不到 Summary「N tests run」，無法確認執行數" >&2
    exit 1
fi
if [[ ${run} -eq 0 ]]; then
    echo "::error::真實資料測試執行數是 0；缺資料或過濾條件把測試全部跳過" >&2
    exit 1
fi

echo "真實資料測試執行數：${run}（清單 ${listed} 條）"
