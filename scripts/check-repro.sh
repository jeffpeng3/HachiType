#!/usr/bin/env bash
# 驗證同一棵原始碼樹連兩次建置得到逐位元組相同的發布產物。
#
# 用法：
#   scripts/check-repro.sh [linux|xwin]
#
#   linux（預設）
#     建置三支出貨 Linux bin（ht-engine、ht-cli、ht-settings-ui），用
#     scripts/pack-release.sh 各打一次 tar.gz，比對兩次的 SHA-256。
#   xwin
#     用 cargo xwin 交叉建置 x64 的 ht_tsf.dll 與 ht-engine.exe，連兩次比對
#     SHA-256。需要 cargo-xwin 與 xwin 的 CRT／SDK 快取（cargo xwin build
#     第一次會自己抓；i686 另外要
#     cargo xwin cache xwin --xwin-arch x86,x86_64,aarch64）。
#     本機沒有 link.exe，這裡驗的是 rust-lld 收 /Brepro 與 /DEBUG:NONE；
#     CI 走 MSVC link.exe，這兩個旗標在 link.exe 沒有本機可驗證（/Brepro
#     是未公開旗標），而且兩支連結器的輸出位元組不會相同——不要拿本機的
#     SHA 去比 CI 的。link.exe 若拒收 /Brepro，build-windows 會紅，
#     處理步驟見 docs/release.md「可重現建置」。
#
# 兩次建置之間會 touch 自家 crate 的 .rs（只改 mtime、不改內容），逼 cargo
# 重編；第三方相依不動，一趟約一分鐘。建置一律用 MBX_DISABLE=1，避免 mbx
# 快取讓第二次直接命中、失去驗證意義。
#
# 前提：兩次建置要用同一個 checkout 路徑。原始碼的絕對路徑會編進
# ht-engine／ht-cli（panic 位置），換目錄建置輸出一定不同；CI 的 runner
# 路徑固定，重跑不受影響。
set -euo pipefail

mode=${1:-linux}
repo=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo"

version=$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -1)
version=${version:-0.0.0}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

force_rebuild() {
    find crates -name '*.rs' -exec touch {} +
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

fail=0
compare() {
    local label=$1 first=$2 second=$3
    if [[ $first == "$second" ]]; then
        echo "可重現  ${label}  ${first}"
    else
        echo "不同      ${label}" >&2
        echo "  第一次：${first}" >&2
        echo "  第二次：${second}" >&2
        fail=1
    fi
}

case $mode in
linux)
    build=(cargo build --locked --release -p ht-engine -p ht-cli -p ht-settings-ui
        --bin ht-engine --bin ht-cli --bin ht-settings-ui)
    export MBX_DISABLE=1

    "${build[@]}"
    scripts/pack-release.sh "$version" "$work/run1" >/dev/null
    first=$(sha256_of "$work/run1/hachitype-${version}-linux-x86_64.tar.gz")

    force_rebuild
    "${build[@]}"
    scripts/pack-release.sh "$version" "$work/run2" >/dev/null
    second=$(sha256_of "$work/run2/hachitype-${version}-linux-x86_64.tar.gz")

    compare "hachitype-${version}-linux-x86_64.tar.gz" "$first" "$second"
    ;;
xwin)
    target=x86_64-pc-windows-msvc
    build=(cargo xwin build --locked --release --target "$target"
        -p ht-tsf-dll -p ht-engine --lib --bin ht-engine)
    export MBX_DISABLE=1

    "${build[@]}"
    out="target/${target}/release"
    first_dll=$(sha256_of "$out/ht_tsf.dll")
    first_exe=$(sha256_of "$out/ht-engine.exe")

    force_rebuild
    "${build[@]}"
    second_dll=$(sha256_of "$out/ht_tsf.dll")
    second_exe=$(sha256_of "$out/ht-engine.exe")

    compare "ht_tsf.dll（x64）" "$first_dll" "$second_dll"
    compare "ht-engine.exe（x64）" "$first_exe" "$second_exe"
    ;;
-h | --help | help)
    sed -n '2,26p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
*)
    echo "不認得的模式：${mode}（可用 linux、xwin）" >&2
    exit 2
    ;;
esac

if [[ $fail -ne 0 ]]; then
    echo "結果：兩次建置不同，可重現性沒有成立。" >&2
    exit 1
fi
echo "結果：兩次建置逐位元組相同。"
