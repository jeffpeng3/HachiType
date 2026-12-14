#!/usr/bin/env bash
# 讀 repo 內固定的資料包設定檔（ci/data-bundle.env），輸出 workflow 要用的
# 資料包 URL 與 SHA-256。CI（ci.yml）與手動發版（release.yml）共用這支。
#
# 用法：
#   scripts/data-bundle-env.sh [<env 檔，預設 ci/data-bundle.env>]
#
# 環境變數（選用，release.yml 的 workflow_dispatch 輸入用）：
#   URL_OVERRIDE     非空時取代檔內的 URL
#   SHA256_OVERRIDE  非空時取代檔內的 SHA256
#
# stdout（每行一個 key=value，可直接追加到 $GITHUB_OUTPUT）：
#   url=<資料包 URL>
#   sha256=<小寫 64 位十六進位的 SHA-256>
#
# 規則（任一不符就印 ::error:: 並 exit 1，不退回沒有資料的降級環境）：
#   - 檔案不存在。
#   - 缺 URL 或 SHA256、值為空。
#   - URL 不是 http:// 或 https:// 開頭。
#   - SHA256 不是 64 位十六進位（大小寫都接受，輸出轉小寫）。
#   - 檔案裡有不認得的鍵（視為打錯字，例如 SHA=...）。
#   - 覆寫值本身也要通過上面同樣的檢查；缺檔時覆寫不能救。
#
# 設定檔只接受 `KEY=value` 行與 `#` 註解；不 source、不執行內容，所以
# `URL=...` 的等號後面整段都算值（查詢字串裡的 `=` 不會被切掉）。
set -euo pipefail

export LC_ALL=C

usage() {
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
}

fail() {
    printf '::error::%s\n' "$*" >&2
    exit 1
}

trim() {
    local s=$1
    s=${s#"${s%%[![:space:]]*}"}
    s=${s%"${s##*[![:space:]]}"}
    printf '%s' "${s}"
}

if [[ ${1:-} == -h || ${1:-} == --help ]]; then
    usage
    exit 0
fi
if [[ $# -gt 1 ]]; then
    usage >&2
    exit 2
fi

env_file=${1:-ci/data-bundle.env}
if [[ ! -f ${env_file} ]]; then
    fail "找不到資料包設定檔 ${env_file}（CI 與發版 workflow 都讀 repo 內的 ci/data-bundle.env；格式見 docs/release.md）。"
fi

url=
sha=
lineno=0
while IFS= read -r raw || [[ -n ${raw} ]]; do
    lineno=$((lineno + 1))
    line=$(trim "${raw%$'\r'}")
    [[ -z ${line} ]] && continue
    [[ ${line} == \#* ]] && continue
    if [[ ${line} != *=* ]]; then
        fail "${env_file}:${lineno} 不是 KEY=value 行：${line}"
    fi
    key=$(trim "${line%%=*}")
    value=$(trim "${line#*=}")
    case ${key} in
        URL) url=${value} ;;
        SHA256) sha=${value} ;;
        *) fail "${env_file}:${lineno} 有不認得的鍵 ${key}；這份檔案只接受 URL 與 SHA256。" ;;
    esac
done <"${env_file}"

# 驗一組值：$1=來源描述 $2=url $3=sha；通過後把正規化結果寫回全域 url／sha。
check() {
    local source=$1 raw_url=$2 raw_sha=$3 lowered
    if [[ -z ${raw_url} ]]; then
        fail "${source} 的資料包 URL 是空的；必須同時提供 URL 與 SHA256（見 ci/data-bundle.env）。"
    fi
    if [[ -z ${raw_sha} ]]; then
        fail "${source} 的資料包 SHA256 是空的；不允許跳過資料包雜湊檢查（見 ci/data-bundle.env）。"
    fi
    case ${raw_url} in
        http://* | https://*) ;;
        *) fail "${source} 的資料包 URL 不是 http(s):// 開頭：${raw_url}" ;;
    esac
    lowered=$(printf '%s' "${raw_sha}" | tr '[:upper:]' '[:lower:]')
    if [[ ! ${lowered} =~ ^[0-9a-f]{64}$ ]]; then
        fail "${source} 的資料包 SHA256 不是 64 位十六進位：${raw_sha}"
    fi
    url=${raw_url}
    sha=${lowered}
}

check "${env_file}" "${url}" "${sha}"

url_override=${URL_OVERRIDE:-}
sha_override=${SHA256_OVERRIDE:-}
if [[ -n ${url_override} || -n ${sha_override} ]]; then
    check "URL_OVERRIDE／SHA256_OVERRIDE" \
        "${url_override:-${url}}" "${sha_override:-${sha}}"
fi

printf 'url=%s\nsha256=%s\n' "${url}" "${sha}"
