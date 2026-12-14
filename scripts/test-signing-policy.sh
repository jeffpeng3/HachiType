#!/usr/bin/env bash
# scripts/signing-policy.sh 的測試（CI-1）。CI 的 linux job 會跑這支。
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
policy="${repo_root}/scripts/signing-policy.sh"

failures=0
pass() { printf 'PASS %s\n' "$1"; }
fail() {
    printf 'FAIL %s\n' "$1" >&2
    failures=$((failures + 1))
}

run() {
    local label=$1 want=$2
    shift 2
    local status=0
    "${policy}" "$@" >/dev/null 2>&1 || status=$?
    if [[ ${status} -eq ${want} ]]; then
        pass "${label}"
    else
        fail "${label}（預期 exit ${want}，得到 ${status}）"
    fi
}

run '沒有 secret：允許未簽章發版' 0 false false
run '有 secret 且簽章成功：允許' 0 true true
run '有 secret 但簽章失敗：拒絕 publish' 1 true false
run 'requested 非 true/false：設定錯誤' 2 maybe false
run 'signed 非 true/false：設定錯誤' 2 false maybe
run '參數個數錯誤：設定錯誤' 2 true

if [[ ${failures} -ne 0 ]]; then
    printf '簽章政策測試失敗：%d 項\n' "${failures}" >&2
    exit 1
fi
printf '簽章政策測試全部通過\n'
