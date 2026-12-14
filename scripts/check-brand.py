#!/usr/bin/env python3
"""品牌識別字 gate：repo 內不得留下舊品牌前綴。

品牌是 HachiType，縮寫 `ht`。舊前綴（本檔以 `OLD` 表示，兩個字母）曾在 crate
名、Rust 識別字、環境變數、路徑字串與執行檔名裡當命名空間；改名後只允許出現在
下面 allowlist 列出的情境。

檢查範圍：`git ls-files` 的追蹤檔與未忽略的新檔（文字檔），以及 root workspace
的 package 名。

allowlist 只有四類：

1. `0CJADIC`：日文 pack 的舊檔頭 magic（現行 `HTJADIC`）；只保留在拒絕
   舊 pack 的明確錯誤、測試與文件說明，不是品牌字串。
2. 開發機的外部絕對路徑（`/mnt/work/OLD/...`、`Z:\\mnt\\work\\OLD\\...`）：
   資料根目錄的上一層，實際搬移不在改名包內。
3. `keys_fuzz_golden.json`：隨機按鍵 golden 的 preedit 字面，`HT[A-Z]` 是亂數
   碰巧撞出的字母，改掉會讓 golden 與輸入不一致。
4. `docs/CHANGELOG.md` 的 `OLD-`：升級說明必須指出舊版名稱，讀者才知道要
   移除哪個版本；只允許這一個檔的 `OLD-`，不放寬到整個 docs。

用法：

    python3 scripts/check-brand.py
    python3 scripts/check-brand.py --show-allowed   # 連 allowlist 命中一起列出

違規回 1，乾淨回 0。
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

# 拆成兩段組出來：這支腳本本身也是被檢查的檔案。
OLD = "j" + "c"
OLD_UPPER = OLD.upper()

# 舊前綴的合法字元邊界：前後不能接英數或底線，否則就是別的識別字（例如
# `objc`）。
PATTERNS = (
    rf"(?<![A-Za-z0-9_]){re.escape(OLD)}-",
    rf"(?<![A-Za-z0-9_]){re.escape(OLD)}_",
    rf"(?<![A-Za-z0-9_]){re.escape(OLD)}\.",
    rf"(?<![A-Za-z0-9_]){re.escape(OLD)}[A-Z]",
    rf"(?<![A-Za-z0-9_]){re.escape(OLD_UPPER)}_",
    rf"(?<![A-Za-z0-9_]){re.escape(OLD_UPPER)}[A-Z]",
    rf"(?<![A-Za-z0-9_]){re.escape(OLD)}(?![A-Za-z0-9_])",
    rf"(?<![A-Za-z0-9_]){re.escape(OLD_UPPER)}(?![A-Za-z0-9_])",
)
TOKEN = re.compile("|".join(PATTERNS))

# 整個檔案都是隨機字面，直接跳過（不是品牌 token）。
SKIP_FILES: tuple[tuple[re.Pattern[str], str], ...] = (
    (
        re.compile(r"(?:^|/)keys_fuzz_golden\.json$"),
        "隨機按鍵 golden 的字面，不是品牌 token",
    ),
)

# (套用的檔案路徑 regex, 要從該行抹掉的文字 regex, 理由)
ALLOWED: tuple[tuple[re.Pattern[str], re.Pattern[str], str], ...] = (
    (
        re.compile(r"."),
        re.compile(r"0CJADIC"),
        "日文 pack 檔頭 magic，沿用前身 0c-ime 的資料格式",
    ),
    (
        re.compile(r"."),
        re.compile(rf"/mnt/work/{re.escape(OLD)}(?![A-Za-z0-9_-])"),
        "開發機的外部絕對路徑（資料根目錄的上一層），不在 repo 內",
    ),
    (
        re.compile(r"."),
        re.compile(rf"[A-Za-z]:\\mnt\\work\\{re.escape(OLD)}(?![A-Za-z0-9_-])"),
        "Windows 上對應同一個外部資料根目錄的路徑",
    ),
    (
        re.compile(r"^docs/CHANGELOG\.md$"),
        re.compile(rf"{re.escape(OLD)}-"),
        "CHANGELOG 的升級說明必須指出舊版名稱，讀者才知道要移除哪個版本",
    ),
)

# 只看文字檔；這些副檔名或整棵目錄不進檢查（建置產物、第三方授權全文除外，
# 授權全文也要乾淨，所以不排除）。
BINARY_SUFFIXES = {
    ".bin",
    ".pack",
    ".gguf",
    ".onnx",
    ".safetensors",
    ".png",
    ".jpg",
    ".ico",
    ".exe",
    ".dll",
    ".pfx",
}


def tracked_files() -> list[Path]:
    out = subprocess.run(
        ["git", "-C", str(REPO), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        check=True,
        capture_output=True,
    ).stdout
    return [REPO / name for name in out.decode().split("\0") if name]


def scrub(path: str, text: str) -> tuple[str, int]:
    """把 allowlisted 文字從一行裡抹掉，回傳（剩下要檢查的文字, 命中次數）。"""
    hits = 0
    for path_re, text_re, _reason in ALLOWED:
        if not path_re.search(path):
            continue
        text, count = text_re.subn("", text)
        hits += count
    return text, hits


def scan() -> tuple[list[str], dict[str, int]]:
    violations: list[str] = []
    allowed: dict[str, int] = {}
    for file in tracked_files():
        if file.suffix.lower() in BINARY_SUFFIXES:
            continue
        try:
            raw = file.read_bytes()
        except OSError as err:
            violations.append(f"{file.relative_to(REPO)}: 無法讀取：{err}")
            continue
        if b"\0" in raw[:8192]:
            continue
        rel = file.relative_to(REPO).as_posix()
        for match in TOKEN.finditer(rel):
            violations.append(f"{rel}: 檔名含舊前綴 {match.group(0)!r}")
        if any(pattern.search(rel) for pattern, _reason in SKIP_FILES):
            allowed[rel] = allowed.get(rel, 0) + 1
            continue
        for number, line in enumerate(raw.decode("utf-8", "replace").splitlines(), 1):
            text, hits = scrub(rel, line)
            if hits:
                allowed[rel] = allowed.get(rel, 0) + hits
            for match in TOKEN.finditer(text):
                violations.append(f"{rel}:{number}: {match.group(0)!r}  {line.strip()[:160]}")
    return violations, allowed


def check_package_names() -> list[str]:
    out = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=REPO,
        check=True,
        capture_output=True,
    ).stdout
    meta = json.loads(out)
    problems = []
    for package in meta["packages"]:
        name = package["name"]
        if not name.startswith("ht-"):
            problems.append(f"cargo metadata: package {name!r} 不是 ht-*")
        if TOKEN.search(name):
            problems.append(f"cargo metadata: package {name!r} 含舊前綴")
    return problems


def main() -> int:
    show_allowed = "--show-allowed" in sys.argv[1:]
    violations, allowed = scan()
    violations.extend(check_package_names())

    if show_allowed:
        for path, count in sorted(allowed.items()):
            print(f"allowlist: {path}  {count} 處")

    if violations:
        for line in violations:
            print(line)
        print(f"\n共 {len(violations)} 處舊品牌前綴。allowlist 理由見 {Path(__file__).name} 檔頭。")
        return 1
    print("乾淨：沒有舊品牌前綴（allowlist 之外）。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
