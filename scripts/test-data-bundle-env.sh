#!/usr/bin/env bash
# scripts/data-bundle-env.sh 的案例測試。CI 的 linux-lint job 會跑這支。
#
# 資料包 URL／SHA256 的單一來源是 repo 內的 ci/data-bundle.env；workflow 只讀
# 這份檔案。這支測的是「讀的人不會放寬」：缺檔、缺值、空值、格式錯誤、未知的鍵
# 都要 exit 1 並印 ::error::，正常檔案與 workflow_dispatch 覆寫要拿到正規化後的值。
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
script="${repo_root}/scripts/data-bundle-env.sh"

work=$(mktemp -d)
trap 'rm -rf "${work}"' EXIT

failures=0
pass() { printf 'PASS %s\n' "$1"; }
fail() {
    printf 'FAIL %s\n' "$1" >&2
    failures=$((failures + 1))
}

# 測試用的固定值，不是真的資料包。
sha=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
sha_upper=$(printf '%s' "${sha}" | tr '[:lower:]' '[:upper:]')
url=https://example.invalid/hachitype-data/hachitype-data-test.tar.zst
url2=https://example.invalid/hachitype-data/hachitype-data-override.tar.zst

status=0
out=''
err=''
# run <env 檔，空字串代表不給參數用預設路徑> [KEY=VALUE ...（覆寫用）]
run() {
    local file=$1
    shift
    : >"${work}/out"
    : >"${work}/err"
    status=0
    (
        cd "${repo_root}"
        if [[ -n ${file} ]]; then
            env "$@" bash "${script}" "${file}"
        else
            env "$@" bash "${script}"
        fi
    ) >"${work}/out" 2>"${work}/err" || status=$?
    out=$(cat "${work}/out")
    err=$(cat "${work}/err")
}

want_status() {
    local label=$1 want=$2
    if [[ ${status} -eq ${want} ]]; then
        pass "${label}"
    else
        fail "${label}（預期 exit ${want}，得到 ${status}；stderr：${err}）"
    fi
}

want_out() {
    local label=$1 text=$2
    if grep -Fxq -- "${text}" "${work}/out"; then
        pass "${label}"
    else
        fail "${label}（stdout 找不到整行：${text}；實際：${out}）"
    fi
}

want_out_regex() {
    local label=$1 re=$2
    if grep -Eq -- "${re}" "${work}/out"; then
        pass "${label}"
    else
        fail "${label}（stdout 沒有符合 ${re} 的行；實際：${out}）"
    fi
}

want_err() {
    local label=$1 text=$2
    if grep -Fq -- "${text}" "${work}/err"; then
        pass "${label}"
    else
        fail "${label}（stderr 找不到：${text}；實際：${err}）"
    fi
}

printf '== repo 內的 ci/data-bundle.env（workflow 實際讀的那份）==\n'
run ''
want_status '預設路徑的 ci/data-bundle.env 讀得到' 0
want_out_regex 'URL 是 https://' '^url=https://[^[:space:]]+$'
want_out_regex 'SHA256 是 64 位小寫十六進位' '^sha256=[0-9a-f]{64}$'

printf '== 正常檔案：註解、空行與前後空白都能吃掉 ==\n'
cat >"${work}/good.env" <<EOF
# 資料包設定：換資料包時同時更新 URL 與 SHA256。
URL=${url}
SHA256=${sha}
EOF
run "${work}/good.env"
want_status '正常檔案 exit 0' 0
want_out '輸出檔內的 URL' "url=${url}"
want_out '輸出檔內的 SHA256' "sha256=${sha}"

printf '== CRLF 與值前後空白 ==\n'
printf '# CRLF 檔\r\n\r\n  URL=  %s  \r\nSHA256=%s\r\n' "${url}" "${sha}" >"${work}/crlf.env"
run "${work}/crlf.env"
want_status 'CRLF 與空白不影響解析' 0
want_out 'CRLF 檔仍輸出同一組值' "sha256=${sha}"

printf '== SHA256 大小寫正規化 ==\n'
cat >"${work}/upper.env" <<EOF
URL=${url}
SHA256=${sha_upper}
EOF
run "${work}/upper.env"
want_status '大寫 SHA256 可接受' 0
want_out '大寫 SHA256 轉成小寫' "sha256=${sha}"

printf '== 缺檔 ==\n'
run "${work}/missing.env"
want_status '缺檔 exit 1' 1
want_err '缺檔印出 ::error::' '::error::'
want_err '缺檔訊息指名設定檔' 'ci/data-bundle.env'

printf '== 空值與缺值 ==\n'
printf 'URL=\nSHA256=%s\n' "${sha}" >"${work}/empty-url.env"
run "${work}/empty-url.env"
want_status 'URL 空值 exit 1' 1
want_err 'URL 空值的訊息提到 URL' 'URL'

printf 'URL=%s\nSHA256=\n' "${url}" >"${work}/empty-sha.env"
run "${work}/empty-sha.env"
want_status 'SHA256 空值 exit 1' 1
want_err 'SHA256 空值的訊息提到 SHA256' 'SHA256'

printf '# 只有註解\n\n' >"${work}/no-keys.env"
run "${work}/no-keys.env"
want_status '沒有任何鍵 exit 1' 1

printf 'URL=%s\n' "${url}" >"${work}/only-url.env"
run "${work}/only-url.env"
want_status '缺 SHA256 這一行 exit 1' 1

printf '== 格式錯誤 ==\n'
printf 'URL=%s\nSHA256=%s\n' "${url}" "${sha%?}" >"${work}/short-sha.env"
run "${work}/short-sha.env"
want_status 'SHA256 少一位 exit 1' 1
want_err 'SHA256 格式錯誤的訊息' '64'

printf 'URL=%s\nSHA256=%s\n' "${url}" "$(printf '%s' "${sha}" | tr '0-9a-f' 'g-z')" >"${work}/non-hex.env"
run "${work}/non-hex.env"
want_status 'SHA256 非十六進位 exit 1' 1

printf 'URL=%s\nSHA=%s\n' "${url}" "${sha}" >"${work}/typo-key.env"
run "${work}/typo-key.env"
want_status '未知的鍵（SHA 打錯）exit 1' 1
want_err '未知的鍵會指名鍵名' '不認得的鍵 SHA'

printf 'URL=%s\nSHA256=%s\n' "example.invalid/hachitype-data/test.tar.zst" "${sha}" >"${work}/no-scheme.env"
run "${work}/no-scheme.env"
want_status 'URL 沒有 http(s):// exit 1' 1

printf 'URL %s\nSHA256=%s\n' "${url}" "${sha}" >"${work}/no-equals.env"
run "${work}/no-equals.env"
want_status '不是 KEY=value 的行 exit 1' 1

printf '== workflow_dispatch 覆寫（release.yml 的輸入）==\n'
run "${work}/good.env" "URL_OVERRIDE=${url2}" "SHA256_OVERRIDE=${sha_upper}"
want_status '覆寫可接受' 0
want_out 'URL 覆寫生效' "url=${url2}"
want_out 'SHA256 覆寫也正規化' "sha256=${sha}"

run "${work}/good.env" "URL_OVERRIDE=${url2}"
want_status '只覆寫 URL 仍從檔案取 SHA256' 0
want_out '只覆寫 URL 時 URL 換掉' "url=${url2}"
want_out '只覆寫 URL 時 SHA256 沿用檔案值' "sha256=${sha}"

run "${work}/good.env" "URL_OVERRIDE=" "SHA256_OVERRIDE=${sha}"
want_status '空的覆寫等於沒給 exit 0' 0
want_out '空的覆寫沿用檔案值' "url=${url}"

run "${work}/good.env" "SHA256_OVERRIDE=not-a-sha"
want_status '覆寫值格式錯誤也要 exit 1' 1

run "${work}/missing.env" "URL_OVERRIDE=${url2}" "SHA256_OVERRIDE=${sha}"
want_status '缺檔時覆寫也不能救 exit 1' 1

printf '== workflow 不得再讀 repo variables ==\n'
if grep -rn 'vars\.HT_DATA' "${repo_root}/.github" >"${work}/vars.txt" 2>&1; then
    fail 'workflow 仍在讀 vars.HT_DATA_*（應改讀 ci/data-bundle.env）：'
    cat "${work}/vars.txt" >&2
else
    pass 'workflow 沒有 vars.HT_DATA_*'
fi

printf '== workflow 的資料包步驟都經過 data-bundle-env.sh ==\n'
for workflow in ci.yml release.yml; do
    if grep -Fq 'scripts/data-bundle-env.sh' "${repo_root}/.github/workflows/${workflow}"; then
        pass "${workflow} 有讀 ci/data-bundle.env 的步驟"
    else
        fail "${workflow} 沒有讀 ci/data-bundle.env 的步驟"
    fi
done

if [[ ${failures} -ne 0 ]]; then
    printf '資料包設定測試失敗：%d 項\n' "${failures}" >&2
    exit 1
fi
printf '資料包設定測試全部通過\n'
