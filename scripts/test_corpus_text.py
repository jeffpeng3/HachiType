#!/usr/bin/env python3
"""scripts/test_corpus_text.py：corpus_text.py 的 unittest（不碰網路、不開引擎）。

跑法：uv run python scripts/test_corpus_text.py
"""

import http.server
import importlib.util
import pathlib
import subprocess
import sys
import tempfile
import threading
import unittest

HERE = pathlib.Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("corpus_text", HERE / "corpus_text.py")
corpus_text = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(corpus_text)


SAMPLE_HTML = """<!DOCTYPE html>
<html><head><title>標題</title><style>.x{color:red}</style>
<script>var x = "<p>不該出現</p>";</script></head>
<body>
  <h1>今天的天氣</h1>
  <p>早安，<b>世界</b>！&amp; 你好&nbsp;&nbsp;  朋友。</p>
  <div>第一行<br>第二行</div>
  <ul><li>項目一</li><li>項目二</li></ul>
  <noscript>要開 JavaScript</noscript>
  <p>數字&#x4E2D;文與&copy;符號</p>
</body></html>
"""


class ExtractTextTest(unittest.TestCase):
    def test_visible_text_keeps_blocks_and_drops_script_style(self):
        text = corpus_text.extract_text(SAMPLE_HTML)
        self.assertIn("今天的天氣", text)
        self.assertIn("早安，世界！& 你好 朋友。", text)
        self.assertIn("第一行", text)
        self.assertIn("第二行", text)
        self.assertIn("項目一", text)
        self.assertIn("項目二", text)
        self.assertNotIn("不該出現", text)
        self.assertNotIn("color:red", text)
        self.assertNotIn("標題", text, "head 不算可見文字")
        self.assertNotIn("JavaScript", text)
        self.assertTrue(text.endswith("\n"))
        lines = text.splitlines()
        self.assertEqual(lines[0], "今天的天氣")
        self.assertIn("項目一", lines)
        self.assertNotIn("", lines, "空行要去掉")

    def test_whitespace_is_normalized_and_entities_decoded(self):
        text = corpus_text.extract_text(
            "<p>A\t\tB\u3000C\u00a0D</p><p>&lt;tag&gt; &quot;q&quot; &#20013;</p>"
        )
        self.assertEqual(text, 'A B C D\n<tag> "q" 中\n')

    def test_empty_html_gives_empty_text(self):
        self.assertEqual(corpus_text.extract_text("<html><body></body></html>"), "")
        self.assertEqual(corpus_text.extract_text("<script>only()</script>"), "")


class DecodeTest(unittest.TestCase):
    def test_content_type_charset_wins(self):
        data = "中文".encode("big5")
        text = corpus_text.decode_html(data, "text/html; charset=big5")
        self.assertEqual(text, "中文")

    def test_meta_charset_is_used_when_header_missing(self):
        data = b'<meta charset="big5"><p>' + "中文".encode("big5")
        self.assertIn("中文", corpus_text.decode_html(data))

    def test_utf8_fallback_and_replacement_warning(self):
        warnings = []
        text = corpus_text.decode_html("中文".encode("utf-8"), None, warnings)
        self.assertEqual(text, "中文")
        self.assertEqual(warnings, [])
        broken = b"\xff\xfe\xff"
        warnings = []
        corpus_text.decode_html(broken, None, warnings)
        self.assertTrue(any("容錯" in w or "解不開" in w for w in warnings), warnings)


class _SampleHandler(http.server.BaseHTTPRequestHandler):
    body = SAMPLE_HTML.encode("utf-8")

    def do_GET(self):  # noqa: N802 - BaseHTTPRequestHandler 的介面
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(self.body)))
        self.end_headers()
        self.wfile.write(self.body)

    def log_message(self, *_args):
        pass


class FetchUrlTest(unittest.TestCase):
    """`--url` 成功路徑用本機 http.server（不連外網）。"""

    def test_fetch_url_extracts_visible_text(self):
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _SampleHandler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            url = "http://127.0.0.1:%d/page.html" % server.server_address[1]
            text = corpus_text.fetch_url(url)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)
        # 抽出來的是可見文字，不是原始 HTML。
        self.assertNotIn("<", text)
        self.assertNotIn("DOCTYPE", text)
        self.assertIn("今天的天氣", text)
        self.assertIn("早安，世界！& 你好 朋友。", text)
        self.assertNotIn("不該出現", text)
        self.assertTrue(text.endswith("\n"))

    def test_cli_url_mode_writes_extracted_text(self):
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _SampleHandler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            url = "http://127.0.0.1:%d/page.html" % server.server_address[1]
            run = subprocess.run(
                [sys.executable, str(HERE / "corpus_text.py"), "url", url],
                capture_output=True,
            )
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)
        self.assertEqual(run.returncode, 0, run.stderr.decode("utf-8", "replace"))
        text = run.stdout.decode("utf-8")
        self.assertNotIn("<", text)
        self.assertIn("今天的天氣", text)
        self.assertNotIn("不該出現", text)


class FetchErrorTest(unittest.TestCase):
    def test_non_http_scheme_reports_clear_error_without_network(self):
        with self.assertRaises(corpus_text.CorpusTextError) as ctx:
            corpus_text.fetch_url("ftp://example.invalid/x")
        self.assertIn("只支援 http", str(ctx.exception))

    def test_missing_host_is_an_error(self):
        with self.assertRaises(corpus_text.CorpusTextError):
            corpus_text.fetch_url("https:///path")


class CliTest(unittest.TestCase):
    def test_html_mode_writes_extracted_text(self):
        with tempfile.TemporaryDirectory(prefix="corpus-text-test-") as tmp:
            path = pathlib.Path(tmp) / "page.html"
            path.write_text(SAMPLE_HTML, encoding="utf-8")
            run = subprocess.run(
                [sys.executable, str(HERE / "corpus_text.py"), "html", str(path)],
                capture_output=True,
            )
            self.assertEqual(run.returncode, 0, run.stderr.decode("utf-8", "replace"))
            text = run.stdout.decode("utf-8")
            self.assertIn("今天的天氣", text)
            self.assertNotIn("不該出現", text)

    def test_bad_usage_exits_2(self):
        run = subprocess.run(
            [sys.executable, str(HERE / "corpus_text.py")], capture_output=True
        )
        self.assertEqual(run.returncode, 2)

    def test_missing_html_file_exits_1(self):
        run = subprocess.run(
            [
                sys.executable,
                str(HERE / "corpus_text.py"),
                "html",
                "/tmp/opencode/definitely-not-here-%d.html" % 0xDEAD,
            ],
            capture_output=True,
        )
        self.assertEqual(run.returncode, 1)
        self.assertIn("讀不到", run.stderr.decode("utf-8", "replace"))


if __name__ == "__main__":
    unittest.main()
