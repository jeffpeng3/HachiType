#!/usr/bin/env bash
# 用「解開後的資料包」跑全量測試，證明 bundle 自己就足以讓資料測試真的執行。
#
# 用法：
#   scripts/verify-data-bundle-tests.sh <資料包 | 已解開的資料根目錄> [nextest 參數…]
#
# 參數是壓縮檔（.tar.zst／.tzst／.tar.gz／.tgz／.zip）時，解到 mktemp 目錄；
# 是目錄時直接使用。接著把 HT_TESTDATA 指到該根目錄（覆寫呼叫端的值），
# 先跑 scripts/check-data-bundle.sh 驗內容，再跑
# `cargo nextest run --locked --workspace --no-fail-fast`。
# 剩下的參數原樣接在 nextest 後面，例如 -- --test-threads 4。
#
# 為什麼要解開再跑：2026-11-29 的 CI run 46264317161 直接拿資料根目錄跑
# 全量測試，卻沒驗「bundle 解開後」是否自足，結果 7 條資料測試因為
# build-zh-bigram/manifest.json 與 ja-src/lexicon/words.tsv 沒出貨而紅。
# 建完 bundle 就在解開後的目錄上跑一次，缺檔會在這裡現形。
#
# 需要的工具：cargo、cargo-nextest、tar；.zip 另外需要 unzip。
set -euo pipefail

export LC_ALL=C

usage() {
    awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
}

if [[ ${1:-} == -h || ${1:-} == --help ]]; then
    usage
    exit 0
fi

source_arg=${1:-}
shift || true

if [[ -z ${source_arg} ]]; then
    usage >&2
    exit 2
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "找不到 cargo" >&2
    exit 2
fi
if ! cargo nextest --version >/dev/null 2>&1; then
    echo "找不到 cargo-nextest；先安裝與 mise.toml 同版本的 cargo-nextest" >&2
    exit 2
fi

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
work=
cleanup() {
    if [[ -n ${work} ]]; then
        rm -rf "${work}"
    fi
}
trap cleanup EXIT

extract_bundle() {
    local bundle=$1
    local dest=$2
    mkdir -p "${dest}"
    case ${bundle} in
        *.zip)
            if ! command -v unzip >/dev/null 2>&1; then
                echo "找不到 unzip，無法解開 ${bundle}" >&2
                exit 2
            fi
            unzip -q "${bundle}" -d "${dest}"
            ;;
        *.tar.gz | *.tgz)
            tar -xzf "${bundle}" -C "${dest}"
            ;;
        *.tar.zst | *.tzst | *.tar)
            if ! tar -xf "${bundle}" -C "${dest}"; then
                if command -v zstd >/dev/null 2>&1; then
                    zstd -dc "${bundle}" | tar -xf - -C "${dest}"
                else
                    echo "tar 解不開 ${bundle}，也找不到 zstd" >&2
                    exit 1
                fi
            fi
            ;;
        *)
            echo "不認得的資料包格式：${bundle}（支援 .tar.zst／.tzst／.tar.gz／.tgz／.zip）" >&2
            exit 2
            ;;
    esac
}

data_root=
if [[ -d ${source_arg} ]]; then
    data_root=$(cd "${source_arg}" && pwd -P)
elif [[ -f ${source_arg} ]]; then
    bundle=$(cd "$(dirname "${source_arg}")" && pwd -P)/$(basename "${source_arg}")
    work=$(mktemp -d)
    echo "解開資料包：${bundle} -> ${work}/data"
    extract_bundle "${bundle}" "${work}/data"
    data_root="${work}/data"
    # 壓縮檔可能多一層 hachitype-data/；只找根目錄或下一層的 manifest.json。
    if [[ ! -f ${data_root}/manifest.json ]]; then
        candidates=()
        for dir in "${data_root}"/*/; do
            if [[ -f ${dir}manifest.json ]]; then
                candidates+=("${dir%/}")
            fi
        done
        if [[ ${#candidates[@]} -eq 1 ]]; then
            data_root=${candidates[0]}
        fi
    fi
    if [[ ! -f ${data_root}/manifest.json ]]; then
        echo "資料包裡找不到 manifest.json（解開位置：${work}/data）" >&2
        exit 1
    fi
else
    echo "資料包或資料根目錄不存在：${source_arg}" >&2
    exit 2
fi

echo "資料根目錄：${data_root}"
bash "${repo_root}/scripts/check-data-bundle.sh" "${data_root}"

# 不沿用呼叫端可能設錯的 HT_TESTDATA：測試只讀這一份解開後的資料。
export HT_TESTDATA="${data_root}"
echo "HT_TESTDATA=${HT_TESTDATA}"
echo "跑全量測試：cargo nextest run --locked --workspace --no-fail-fast $*"
cd "${repo_root}"
if [[ -n ${NEXTEST_LOG:-} ]]; then
    # 設 NEXTEST_LOG 時把整輪的人類可讀輸出留下來：後面的
    # `check-real-data-tests.sh --from-log` 直接掃這份 log 驗「真實資料測試真的跑過」，
    # 不必再開一輪 nextest（v0.4.2 的第二輪是 119 支、222 秒）。
    cargo nextest run --locked --workspace --no-fail-fast --color never "$@" 2>&1 | tee "${NEXTEST_LOG}"
else
    cargo nextest run --locked --workspace --no-fail-fast "$@"
fi

echo "全量測試通過（資料根目錄：${data_root}）"
