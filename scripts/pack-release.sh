#!/usr/bin/env bash
# 把 Linux 出貨執行檔打包成可重現的 hachitype-<版本>-linux-x86_64.tar.gz。
#
# 用法：
#   scripts/pack-release.sh <版本> [輸出目錄]
#
# 版本是完整版本（例如 0.4.2 或 0.5.0-rc.1），只用在檔名與封存檔內的目錄名。
# 輸出目錄省略時寫到 target/release-package。預期 target/release/ 已經有
# ht-engine、ht-cli、ht-settings-ui（CI 的「建置 Linux 執行檔」步驟）。
# 產出：
#   <輸出目錄>/hachitype-<版本>-linux-x86_64.tar.gz
#   <輸出目錄>/hachitype-<版本>-linux-x86_64.tar.gz.sha256
#
# 環境：
#   SOURCE_DATE_EPOCH   tar 內所有項目的 mtime；預設 0（1970-01-01 UTC）
#
# 可重現性（與 scripts/data-bundle.sh 同一組條件）：
#   - tar 用 --sort=name，項目順序不隨檔案系統 readdir 改變。
#   - 所有項目 mtime 固定成 SOURCE_DATE_EPOCH。
#   - owner/group 固定 0，並寫數字 UID/GID，不帶建置機的使用者名稱。
#   - gzip 用 -n，不寫入原檔名與時間戳。
#   - 檔案模式固定：bin 下的執行檔 0755，其餘檔案 0644，目錄 0755。
#   同一棵原始碼樹、同一個建置目錄與同樣的工具版本會得到相同 SHA-256。
set -euo pipefail

export LC_ALL=C
export TZ=UTC

usage() {
    sed -n '2,25p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

if [[ ${1:-} == -h || ${1:-} == --help ]]; then
    usage
    exit 0
fi

if [[ $# -lt 1 || -z ${1:-} ]]; then
    echo "用法：scripts/pack-release.sh <版本> [輸出目錄]" >&2
    exit 2
fi

version=$1
out_dir=${2:-target/release-package}
source_date_epoch=${SOURCE_DATE_EPOCH:-0}

repo=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
bin_dir=${repo}/target/release

if ! [[ ${source_date_epoch} =~ ^[0-9]+$ ]]; then
    echo "SOURCE_DATE_EPOCH 必須是整數秒：${source_date_epoch}" >&2
    exit 2
fi
for name in ht-engine ht-cli ht-settings-ui; do
    if [[ ! -f ${bin_dir}/${name} ]]; then
        echo "找不到建置產物 ${bin_dir}/${name}；先跑 cargo build --release" >&2
        exit 2
    fi
done

pkg="hachitype-${version}-linux-x86_64"
stage=$(mktemp -d)
tmp_out=
cleanup() {
    if [[ -n ${tmp_out} ]]; then
        rm -f "${tmp_out}"
    fi
    rm -rf "${stage}"
}
trap cleanup EXIT

root=${stage}/${pkg}
mkdir -p "${root}/bin" "${root}/docs"
install -m 0755 "${bin_dir}/ht-engine" "${root}/bin/ht-engine"
install -m 0755 "${bin_dir}/ht-cli" "${root}/bin/ht-cli"
install -m 0755 "${bin_dir}/ht-settings-ui" "${root}/bin/ht-settings-ui"

cat > "${root}/README-linux.txt" <<'EOF'
HachiType Linux x86_64 tarball
==============================

內容：bin/ht-engine、bin/ht-cli、bin/ht-settings-ui、LICENSE、NOTICE、
legal/（第三方授權）、docs/install.md。

資料：本 tarball **不含**詞典／模型資料包（bundle 不進 git，也不隨
Linux tarball 散布）。引擎需要另外的資料根目錄（manifest.json 與
shipped 檔案），以 --data <資料根目錄> 或 HT_DATA 指定；缺資料時引擎
會拒絕啟動（dev 可設 HT_ALLOW_UNVERIFIED_DATA=1，僅供開發）。

系統相依（動態連結，glibc 系統）：
- glibc：建置於 Ubuntu 24.04（glibc 2.39）；在更舊 glibc 上可能因
  GLIBC_2.39 符號版本不足而無法啟動。用 `ldd bin/ht-engine` 檢查，
  出現 "not found" 或版本錯誤就是不相容。
- ht-settings-ui（GPUI）需要 X11／Wayland 與 fontconfig 執行期函式庫
  （libxkbcommon、libwayland-client、libfontconfig、libasound 等）；
  ht-engine／ht-cli 不需要桌面函式庫。
- 架構：x86_64 only。musl／Alpine 不支援。

驗證：`bin/ht-engine --version`、`bin/ht-cli --version` 應印出版本；
tarball 旁的 .sha256 先核對再解開。
EOF
cp "${repo}/LICENSE" "${repo}/NOTICE" "${root}/"
cp -R "${repo}/legal" "${root}/legal"
cp "${repo}/docs/install.md" "${root}/docs/install.md"

# 模式一律固定，避免 repo 的 umask／檔案模式差異漏進封存檔。
find "${stage}" -type d -exec chmod 0755 {} +
find "${stage}" -type f -exec chmod 0644 {} +
chmod 0755 "${root}/bin/"*

mkdir -p "${out_dir}"
out="${out_dir}/${pkg}.tar.gz"
tmp_out="${out}.tmp.$$"

echo "輸出：${out}"
echo "tar mtime：@${source_date_epoch}；排序：name；壓縮：gzip -n -9"

tar \
    --sort=name \
    --format=gnu \
    --mtime="@${source_date_epoch}" \
    --owner=0 \
    --group=0 \
    --numeric-owner \
    -C "${stage}" \
    -cf - \
    "${pkg}" | gzip -n -9 > "${tmp_out}"

if command -v sha256sum >/dev/null 2>&1; then
    digest=$(sha256sum "${tmp_out}" | awk '{print $1}')
elif command -v shasum >/dev/null 2>&1; then
    digest=$(shasum -a 256 "${tmp_out}" | awk '{print $1}')
else
    echo "找不到 sha256sum 或 shasum，無法計算 tar.gz SHA-256" >&2
    exit 2
fi

bytes=$(wc -c < "${tmp_out}")
echo "tar.gz 大小：${bytes} bytes（$((bytes / 1024 / 1024)) MiB）"
mv -f "${tmp_out}" "${out}"
tmp_out=
printf '%s  %s\n' "${digest}" "${pkg}.tar.gz" > "${out}.sha256"

echo "產出：${out}"
cat "${out}.sha256"
