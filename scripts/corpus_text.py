#!/usr/bin/env python3
"""corpus_text.py：抓網頁／讀本機 HTML，抽可見文字（Python stdlib only）。

給 `ht-replay corpus` 用的文字來源工具，不碰引擎、不產生 fixture：

    uv run python scripts/corpus_text.py url  https://example.com/page
    uv run python scripts/corpus_text.py html path/to/page.html

抽出來的純文字寫到 stdout（UTF-8），錯誤寫到 stderr 並以非 0 結束。

規則：
- 去掉 `<script>`、`<style>`、`<noscript>`、`<head>`、`<template>`、`<svg>`、
  `<iframe>` 裡的內容（不是可見文字）。
- 區塊標籤（`p`／`div`／`li`／`h1`–`h6`／`br`／`tr` …）換行；行內標籤直接
  接起來。
- HTML entity 由 `html.parser`（`convert_charrefs=True`）解碼；不完整的
  entity 原樣保留。
- 每一行內部的空白（含 tab、NBSP `\u00a0`、全形空白 `\u3000`）正規化成
  一個半形空白，行頭行尾去掉；空行丟掉；行與行之間留 `\n`，結尾補一個 `\n`。
- 編碼：HTTP `Content-Type` 的 charset → HTML `<meta charset>`／
  `http-equiv` → 試 utf-8 → 試 big5（cp950）→ utf-8（`errors="replace"`，
  並在 stderr 提醒）。
- URL：用 `urllib`，帶禮貌的 User-Agent、20 秒 timeout；DNS／連線／HTTP
  錯誤都回清楚的訊息（不明確猜測）。
"""

import re
import sys
import urllib.error
import urllib.parse
import urllib.request
from html.parser import HTMLParser

USER_AGENT = "hachitype-corpus/0.1 (dev tool; local corpus fixture generator)"
TIMEOUT_SECONDS = 20

# 內容不是可見文字的標籤（開頭到結尾整段略過）。
SKIP_TAGS = {
    "script",
    "style",
    "noscript",
    "head",
    "template",
    "svg",
    "iframe",
    "object",
    "canvas",
}

# 前後要換行的區塊標籤。
BLOCK_TAGS = {
    "address",
    "article",
    "aside",
    "blockquote",
    "br",
    "dd",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
}

# 行內空白：ASCII 空白＋NBSP＋全形空白等。
SPACE_RE = re.compile(r"[\s\u00a0\u3000]+")

META_CHARSET_RE = re.compile(
    rb"""<meta[^>]+charset\s*=\s*["']?\s*([A-Za-z0-9_\-]+)""", re.IGNORECASE
)


class CorpusTextError(Exception):
    """抽文字失敗（訊息給人看，帶原因）。"""


class _TextExtractor(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.parts = []
        self.skip_depth = 0
        self._skip_stack = []

    def handle_starttag(self, tag, attrs):
        tag = tag.lower()
        if tag in SKIP_TAGS:
            self._skip_stack.append(tag)
            self.skip_depth += 1
            return
        if self.skip_depth:
            return
        if tag in BLOCK_TAGS:
            self.parts.append("\n")

    def handle_startendtag(self, tag, attrs):
        tag = tag.lower()
        if tag in SKIP_TAGS:
            return
        if self.skip_depth:
            return
        if tag in BLOCK_TAGS:
            self.parts.append("\n")

    def handle_endtag(self, tag):
        tag = tag.lower()
        if tag in SKIP_TAGS:
            if tag in self._skip_stack:
                while self._skip_stack:
                    popped = self._skip_stack.pop()
                    self.skip_depth -= 1
                    if popped == tag:
                        break
            elif self.skip_depth:
                self.skip_depth -= 1
            return
        if self.skip_depth:
            return
        if tag in BLOCK_TAGS:
            self.parts.append("\n")

    def handle_data(self, data):
        if self.skip_depth:
            return
        self.parts.append(data)


def normalize_text(text):
    """把抽出的原始文字正規化：行內空白合併、去頭尾、丟空行。"""
    lines = []
    for raw in text.replace("\r\n", "\n").replace("\r", "\n").split("\n"):
        line = SPACE_RE.sub(" ", raw).strip()
        if line:
            lines.append(line)
    if not lines:
        return ""
    return "\n".join(lines) + "\n"


def extract_text(html):
    """HTML → 可見純文字（見模組 docstring 的規則）。"""
    parser = _TextExtractor()
    parser.feed(html)
    parser.close()
    return normalize_text("".join(parser.parts))


def charset_from_content_type(content_type):
    """從 `Content-Type` 抽 charset；沒有回 None。"""
    if not content_type:
        return None
    for part in content_type.split(";"):
        key, _, value = part.strip().partition("=")
        if key.strip().lower() == "charset" and value.strip():
            return value.strip().strip("\"'")
    return None


def decode_html(data, content_type=None, warnings=None):
    """把網頁位元組解成文字：header charset → meta → utf-8 → big5 → replace。"""
    declared = charset_from_content_type(content_type)
    if not declared:
        match = META_CHARSET_RE.search(data[:4096])
        if match:
            declared = match.group(1).decode("ascii", "ignore")
    if declared:
        try:
            return data.decode(declared, "strict")
        except (LookupError, UnicodeDecodeError):
            if warnings is not None:
                warnings.append(
                    "宣告的編碼 %s 解不開，改試 utf-8／big5" % declared
                )
    for encoding in ("utf-8", "big5"):
        try:
            return data.decode(encoding, "strict")
        except UnicodeDecodeError:
            continue
    if warnings is not None:
        warnings.append("編碼判斷不出來，用 utf-8 容錯解碼（可能有替換字元）")
    return data.decode("utf-8", "replace")


def read_html_file(path):
    """讀本機 HTML 檔（UTF-8 或 BOM；解不開再試 big5）。"""
    with open(path, "rb") as handle:
        data = handle.read()
    if data.startswith(b"\xef\xbb\xbf"):
        data = data[3:]
    return data


def fetch_url(url):
    """用 urllib 抓 HTML；回傳解碼後的字串。任何失敗都丟 CorpusTextError。"""
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme not in ("http", "https"):
        raise CorpusTextError(
            "只支援 http／https 網址，收到 %r（要離線就用 --html-file／--text-file）"
            % url
        )
    if not parsed.netloc:
        raise CorpusTextError("網址少了主機名稱：%r" % url)
    request = urllib.request.Request(
        url,
        headers={
            "User-Agent": USER_AGENT,
            "Accept": "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5",
            "Accept-Language": "zh-TW,zh;q=0.9,en;q=0.8,ja;q=0.7",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as response:
            content_type = response.headers.get("Content-Type", "")
            data = response.read()
    except urllib.error.HTTPError as err:
        raise CorpusTextError("抓取 %s 失敗：HTTP %s %s" % (url, err.code, err.reason))
    except urllib.error.URLError as err:
        raise CorpusTextError("抓取 %s 失敗：%s" % (url, err.reason))
    except TimeoutError:
        raise CorpusTextError(
            "抓取 %s 逾時（%s 秒）；要離線就用 --html-file／--text-file"
            % (url, TIMEOUT_SECONDS)
        )
    except OSError as err:
        raise CorpusTextError("抓取 %s 失敗：%s" % (url, err))
    warnings = []
    text = extract_text(decode_html(data, content_type, warnings))
    for warning in warnings:
        print("corpus_text：%s" % warning, file=sys.stderr)
    return text


USAGE = """用法：
  corpus_text.py url <http-or-https-url>   抓網頁並抽可見文字
  corpus_text.py html <path>               讀本機 HTML 並抽可見文字
輸出寫 stdout（UTF-8）；錯誤寫 stderr 並 exit 1。
"""


def main(argv):
    args = list(argv[1:])
    if len(args) != 2 or args[0] not in ("url", "html"):
        print(USAGE, file=sys.stderr)
        return 2
    mode, target = args
    try:
        if mode == "url":
            text = fetch_url(target)
        else:
            data = read_html_file(target)
            warnings = []
            text = extract_text(
                decode_html(data, None, warnings)
            )
            for warning in warnings:
                print("corpus_text：%s" % warning, file=sys.stderr)
    except CorpusTextError as err:
        print("corpus_text：%s" % err, file=sys.stderr)
        return 1
    except OSError as err:
        print("corpus_text：讀不到 %s：%s" % (target, err), file=sys.stderr)
        return 1
    if not text.strip():
        print("corpus_text：%s 抽不到任何文字" % target, file=sys.stderr)
        return 1
    sys.stdout.buffer.write(text.encode("utf-8"))
    sys.stdout.buffer.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
