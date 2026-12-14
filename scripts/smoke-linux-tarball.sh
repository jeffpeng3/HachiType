#!/usr/bin/env bash
# Linux tarball smoke：解開、ldd、--version、必要檔案與資料宣告檢查。
# 用法：scripts/smoke-linux-tarball.sh <tar.gz>
set -euo pipefail
tarball=${1:?用法：scripts/smoke-linux-tarball.sh <tar.gz>}
work=$(mktemp -d)
trap 'rm -rf "${work}"' EXIT
tar -xzf "${tarball}" -C "${work}"
root=$(find "${work}" -mindepth 1 -maxdepth 1 -type d | head -n 1)
[[ -n ${root} ]] || { echo "::error::tarball 內沒有頂層目錄" >&2; exit 1; }
for f in bin/ht-engine bin/ht-cli bin/ht-settings-ui LICENSE NOTICE README-linux.txt docs/install.md; do
  [[ -f ${root}/${f} ]] || { echo "::error::tarball 缺少 ${f}" >&2; exit 1; }
done
grep -q "glibc" "${root}/README-linux.txt" || { echo "::error::README-linux.txt 缺 glibc 宣告" >&2; exit 1; }
grep -q "不含" "${root}/README-linux.txt" || { echo "::error::README-linux.txt 缺資料不隨附宣告" >&2; exit 1; }
for bin in ht-engine ht-cli ht-settings-ui; do
  echo "== ldd ${bin}"
  ldd "${root}/bin/${bin}" | tee "${work}/ldd.txt"
  if grep -q "not found" "${work}/ldd.txt"; then
    echo "::error::${bin} 有未解析的動態相依" >&2; exit 1
  fi
done
"${root}/bin/ht-engine" --version
"${root}/bin/ht-cli" --version
echo "Linux tarball smoke 通過：${tarball}"
