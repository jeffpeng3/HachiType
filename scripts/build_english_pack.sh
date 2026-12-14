#!/bin/sh
# 建置英文詞表資料包：ESDB／SCOWL 正規化 TSV 加產品詞表 → words.bin。
#
# 來源：ref/0c-ime/data/english（esdb.tsv、technical.tsv、source.json、LICENSE.txt）
# 產出：<out>/words.bin、manifest.json、NOTICE.txt；輸出須為新目錄或空目錄。
# 用法：scripts/build_english_pack.sh [來源目錄] [輸出目錄]
set -eu

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
git_dir=$(git -C "$repo" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
shared=
data_root=
if [ -n "$git_dir" ]; then
    shared=$(dirname "$(dirname "$git_dir")")
    data_root=$shared/hachitype-data
fi
if [ -z "$data_root" ]; then
    echo "找不到資料根目錄；請把來源與輸出目錄當參數給" >&2
    exit 2
fi

SOURCE=${1:-$shared/ref/0c-ime/data/english}
OUT=${2:-$data_root/english}

if [ ! -d "$SOURCE" ]; then
    echo "找不到來源目錄：$SOURCE" >&2
    exit 1
fi

if [ -d "$OUT" ] && [ -n "$(ls -A "$OUT")" ]; then
    echo "輸出目錄不是空的：$OUT" >&2
    echo "請先清空後重跑，或把輸出目錄當第二個參數。" >&2
    exit 1
fi

exec cargo run --locked -q -p ht-englishpack --release --features dev -- build --source "$SOURCE" --out "$OUT"
