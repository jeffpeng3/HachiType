#!/bin/sh
# 產生（並驗證可重現）BopoMola 的 tune／holdout 切分清單。
#
# 切分規則由 `ht-cli bench --write-split` 實作：固定 seed=20261212，
# 每個集合對 case id 做 FNV-1a hash 再過 splitmix64 混雜排序，取前 20%（四捨五入）為 holdout。
# CC0 集合的清單進版控（testdata/eval/bopomola/split/holdout.txt）；
# moedict／sw 是 CC BY-ND，清單只寫到評測根的 split/holdout-nd.txt，不進版控。
#
# 用法：
#   scripts/eval/split.sh [--root <評測根>] [--cli <ht-cli 路徑>] [--update-repo]
#
# 預設 root 是 <repo 上一層>/eval/bopomola（prepare-root.sh 的預設）。
# 沒有 --cli 時用 `cargo run --quiet -p ht-cli --`；已有建置產物可直接指定
# --cli target/debug/ht-cli 省編譯。
#
# 行為：
#   1 需要完整評測根（generated/、sw/ 都在），否則提示先跑 prepare-root.sh。
#   2 寫入 <root>/split/{holdout.txt,holdout-nd.txt}。
#   3 再產生一次到暫存目錄，逐位元組比對，證明同一 seed 可重現。
#   4 比對 repo 內的 CC0 清單；不同時列出 SHA-256 並提示 --update-repo。
set -eu

REPO=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
GIT_DIR=$(git -C "$REPO" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
SHARED=
if [ -n "$GIT_DIR" ]; then
	SHARED=$(dirname "$(dirname "$GIT_DIR")")
fi
ROOT=$SHARED/eval/bopomola
CLI=
UPDATE_REPO=0
REPO_LIST=$REPO/testdata/eval/bopomola/split/holdout.txt

usage() {
	sed -n 's/^# \{0,1\}//p' "$0" | sed -n '/^用法：/,/^行為/p'
}

while [ $# -gt 0 ]; do
	case $1 in
	--root)
		ROOT=${2:?--root 需要一個目錄}
		shift 2
		;;
	--root=*)
		ROOT=${1#--root=}
		shift
		;;
	--cli)
		CLI=${2:?--cli 需要一個路徑}
		shift 2
		;;
	--cli=*)
		CLI=${1#--cli=}
		shift
		;;
	--update-repo)
		UPDATE_REPO=1
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		echo "split: 不認得的參數：$1" >&2
		echo "用法：scripts/eval/split.sh [--root DIR] [--cli PATH] [--update-repo]" >&2
		exit 2
		;;
	esac
done

fail() {
	echo "split: $*" >&2
	exit 1
}

run_cli() {
	if [ -n "$CLI" ]; then
		"$CLI" bench "$@"
	else
		cargo run --quiet --manifest-path "$REPO/Cargo.toml" -p ht-cli -- bench "$@"
	fi
}

for rel in generated/trap.readings generated/daily.readings generated/moedict.readings \
	sw/sensitive-reading.txt; do
	[ -f "$ROOT/$rel" ] ||
		fail "缺少 $ROOT/$rel；先跑 scripts/eval/prepare-root.sh --out $ROOT"
done

mkdir -p "$ROOT/split"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/ht-split.XXXXXX")
trap 'rm -rf "$TMP"' EXIT INT TERM

echo "split: 產生切分到 $ROOT/split（seed=20261212）"
run_cli --root "$ROOT" --write-split "$ROOT/split"

echo "split: 再產生一次到 $TMP 驗證可重現"
run_cli --root "$ROOT" --write-split "$TMP" >/dev/null
cmp "$ROOT/split/holdout.txt" "$TMP/holdout.txt" ||
	fail "同一 seed 兩次產生的 holdout.txt 不同；切分不確定"
cmp "$ROOT/split/holdout-nd.txt" "$TMP/holdout-nd.txt" ||
	fail "同一 seed 兩次產生的 holdout-nd.txt 不同；切分不確定"

sha256sum "$ROOT/split/holdout.txt" "$ROOT/split/holdout-nd.txt"

if [ "$UPDATE_REPO" = 1 ]; then
	mkdir -p "$(dirname "$REPO_LIST")"
	cp "$ROOT/split/holdout.txt" "$REPO_LIST"
	echo "split: 已更新 $REPO_LIST"
elif ! cmp "$REPO_LIST" "$ROOT/split/holdout.txt"; then
	echo "split: repo 內的 CC0 清單與這次產生不同：" >&2
	sha256sum "$REPO_LIST" "$ROOT/split/holdout.txt" >&2 || true
	fail "要更新版控清單請加 --update-repo，然後 commit $REPO_LIST"
else
	echo "split: repo 內的 CC0 清單與產生結果一致"
fi
