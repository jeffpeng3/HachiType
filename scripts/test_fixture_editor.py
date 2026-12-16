#!/usr/bin/env python3
"""`scripts/fixture_editor.py` 的單元測試：只測 JSON 編輯／驗證，不碰引擎。

跑法（依 AGENTS.md 用 uv）：

    uv run python scripts/test_fixture_editor.py
    python3 scripts/test_fixture_editor.py
"""

from __future__ import annotations

import importlib.util
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("fixture_editor.py")
spec = importlib.util.spec_from_file_location("fixture_editor", SCRIPT)
assert spec is not None and spec.loader is not None
editor = importlib.util.module_from_spec(spec)
sys.modules["fixture_editor"] = editor
spec.loader.exec_module(editor)

REPO = SCRIPT.parent.parent
REPLAY_FIXTURES = REPO / "testdata" / "replay"

MINIMAL = {
    "format": editor.FIXTURE_FORMAT,
    "format_version": editor.FIXTURE_VERSION,
    "name": "sample",
    "steps": [{"key": "h"}],
}


def run_cli(*argv: str) -> tuple[int, str]:
    out = io.StringIO()
    code = editor.run(list(argv), out=out)
    return code, out.getvalue()


class TempFixture(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write(self, data: dict, name: str = "f.json") -> Path:
        path = self.dir / name
        path.write_text(editor.format_fixture(data), encoding="utf-8")
        return path


class RepoFixturesTest(unittest.TestCase):
    def test_repo_fixtures_are_valid_and_stably_formatted(self) -> None:
        fixtures = sorted(REPLAY_FIXTURES.glob("*.json"))
        self.assertGreaterEqual(len(fixtures), 2, "至少要有手寫 fixture")
        for path in fixtures:
            with self.subTest(path=path.name):
                data = editor.load_fixture(path)
                errors = editor.validate_fixture(data, path.parent)
                self.assertEqual(errors, [])
                text = path.read_text(encoding="utf-8")
                self.assertEqual(editor.format_fixture(data), text, "fixture 要是穩定格式")
                code, out = run_cli("format", "--check", str(path))
                self.assertEqual(code, 0, out)
                self.assertIn("OK", out)

    def test_format_stdout_matches_file_bytes(self) -> None:
        for path in sorted(REPLAY_FIXTURES.glob("*.json")):
            with self.subTest(path=path.name):
                code, out = run_cli("format", "--stdout", str(path))
                self.assertEqual(code, 0)
                self.assertEqual(out, path.read_text(encoding="utf-8"))


class CanonicalTest(unittest.TestCase):
    def test_defaults_are_omitted(self) -> None:
        text = editor.format_fixture(MINIMAL)
        data = json.loads(text)
        self.assertEqual(data["settings"], {}, "預設 settings 要是空物件")
        self.assertEqual(data["driver"], "adapter")
        self.assertEqual(data["name"], "sample")
        self.assertEqual(data["steps"], [{"key": "h"}], "空 expect 不寫")
        self.assertNotIn("description", data)
        self.assertNotIn("expect_document", data)
        self.assertTrue(text.endswith("\n"))

    def test_expect_and_settings_skip_defaults_but_keep_explicit_false(self) -> None:
        data = json.loads(editor.format_fixture(MINIMAL))
        data["settings"] = {"neural": False, "learning": True, "reset_personal": False}
        data["steps"] = [
            {
                "key": "a",
                "expect": {
                    "navigating": False,
                    "candidates_all_literal": False,
                    "candidates_contain": [],
                    "preedit": "ㄘ",
                },
            }
        ]
        text = editor.format_fixture(data)
        out = json.loads(text)
        self.assertEqual(out["settings"]["neural"], False, "neural=false 是明確選項，要留")
        self.assertTrue(out["settings"]["learning"])
        self.assertFalse(out["settings"]["reset_personal"])
        self.assertEqual(
            out["steps"][0]["expect"],
            {"preedit": "ㄘ"},
            "false／空清單是預設值，不序列化",
        )

    def test_key_order_is_stable(self) -> None:
        shuffled = {
            "steps": [{"expect": {"preedit": "ㄘ", "route": "key"}, "key": "h"}],
            "name": "sample",
            "format_version": 1,
            "format": editor.FIXTURE_FORMAT,
        }
        text = editor.format_fixture(shuffled)
        lines = text.splitlines()
        self.assertEqual(lines[1].strip(), '"format": "hachitype-replay-fixture",')
        self.assertEqual(lines[2].strip(), '"format_version": 1,')
        expect_index = next(i for i, line in enumerate(lines) if '"expect"' in line)
        self.assertIn('"route"', lines[expect_index + 1])
        self.assertIn('"preedit"', lines[expect_index + 2])

    def test_observed_round_trips(self) -> None:
        data = json.loads(editor.format_fixture(MINIMAL))
        data["steps"] = [
            {
                "select": 2,
                "observed": {
                    "route": "none",
                    "preedit": "ㄓㄓ子",
                    "composing": True,
                    "revision": 6,
                    "highlighted": 0,
                    "selection": {
                        "index": 2,
                        "candidate_count": 74,
                        "first_choice": "只",
                        "selected": "子",
                    },
                },
            }
        ]
        out = json.loads(editor.format_fixture(data))
        observed = out["steps"][0]["observed"]
        self.assertNotIn("highlighted", observed, "0 是預設值，省略")
        self.assertEqual(observed["selection"]["selected"], "子")
        self.assertEqual(observed["revision"], 6)
        self.assertNotIn("action", observed)


class TokenValidationTest(unittest.TestCase):
    VALID = [
        "h",
        "3",
        "A",
        "!",
        ";",
        "Enter",
        "enter",
        "Down",
        "Space",
        "Tab",
        "Backspace",
        "PageUp",
        "F1",
        "F24",
        "ShiftLeft",
        "ShiftRight",
        "Ctrl",
        "Alt",
        "Win",
        "CapsLock",
        "Shift+a",
        "Ctrl+;",
        "ctrl+shift+F11",
        "Alt+Space",
        "KP7",
        "KP0",
        "KP.",
    ]
    INVALID = ["", "Nope", "Hyper+a", "ShiftLeft+", "F0", "F25", "F01", "a+b", "KP10"]

    def test_valid_tokens(self) -> None:
        for token in self.VALID:
            with self.subTest(token=token):
                errors: list[str] = []
                editor.validate_token(token, "test", errors)
                self.assertEqual(errors, [], token)

    def test_invalid_tokens(self) -> None:
        for token in self.INVALID:
            with self.subTest(token=token):
                errors: list[str] = []
                editor.validate_token(token, "test", errors)
                self.assertTrue(errors, f"{token!r} 應該被擋下")


class ValidateTest(TempFixture):
    def assert_invalid(self, data: dict, needle: str) -> None:
        errors = editor.validate_fixture(data, self.dir)
        self.assertTrue(errors, f"應該要失敗：{data}")
        self.assertTrue(
            any(needle in error for error in errors),
            f"錯誤訊息要含 {needle!r}：{errors}",
        )

    def test_minimal_is_valid(self) -> None:
        self.assertEqual(editor.validate_fixture(MINIMAL, self.dir), [])

    def test_format_and_version(self) -> None:
        self.assert_invalid({**MINIMAL, "format": "other"}, "format 應為")
        self.assert_invalid({**MINIMAL, "format_version": 2}, "format_version 應為")
        self.assert_invalid({**MINIMAL, "bogus": 1}, "不認識的欄位")

    def test_steps_shape(self) -> None:
        self.assert_invalid({**MINIMAL, "steps": []}, "steps 至少要有一項")
        self.assert_invalid({**MINIMAL, "steps": [{}]}, "必須有 key／key_up／probe／event／select")
        self.assert_invalid(
            {**MINIMAL, "steps": [{"key": "h", "event": {"kind": "idle"}}]},
            "只能有一個",
        )
        self.assert_invalid({**MINIMAL, "steps": [{"key": "Nope"}]}, "不認識的鍵名")
        self.assert_invalid({**MINIMAL, "steps": [{"key": "h", "bogus": 1}]}, "不認識的欄位")
        self.assert_invalid({**MINIMAL, "steps": [{"select": -1}]}, "非負整數")
        self.assert_invalid({**MINIMAL, "steps": [{"note": 5}]}, "note 必須是字串")

    def test_event_shape(self) -> None:
        self.assert_invalid(
            {**MINIMAL, "steps": [{"event": {"kind": "nope"}}]}, "event.kind 不認識"
        )
        self.assert_invalid(
            {**MINIMAL, "steps": [{"event": {"kind": "key"}}]}, "要有 named 或 text"
        )
        self.assert_invalid(
            {**MINIMAL, "steps": [{"event": {"kind": "key", "text": "hh"}}]},
            "單一字元",
        )
        self.assert_invalid(
            {**MINIMAL, "steps": [{"event": {"kind": "select", "revision": 1}}]},
            "select.id",
        )
        self.assert_invalid(
            {**MINIMAL, "steps": [{"event": {"kind": "focus", "field": "secret"}}]},
            "focus.field",
        )
        good = {
            **MINIMAL,
            "steps": [
                {"event": {"kind": "idle"}},
                {"event": {"kind": "toggle"}},
                {"event": {"kind": "focus", "field": "blocked"}},
                {"event": {"kind": "select", "revision": 3, "id": 1}},
                {"event": {"kind": "key", "named": "enter"}},
                {"event": {"kind": "key_up", "named": {"shift": "right"}, "time_ms": 100}},
                {"key_up": "ShiftLeft"},
                {"probe": "j"},
            ],
        }
        self.assertEqual(editor.validate_fixture(good, self.dir), [])

    def test_expect_types(self) -> None:
        self.assert_invalid(
            {**MINIMAL, "steps": [{"key": "h", "expect": {"preedit": 5}}]},
            "expect.preedit 必須是字串",
        )
        self.assert_invalid(
            {**MINIMAL, "steps": [{"key": "h", "expect": {"navigating": "yes"}}]},
            "expect.navigating 必須是 true/false",
        )
        self.assert_invalid(
            {**MINIMAL, "steps": [{"key": "h", "expect": {"candidates": "我"}}]},
            "expect.candidates 必須是字串陣列",
        )
        self.assert_invalid(
            {**MINIMAL, "steps": [{"key": "h", "expect": {"bogus": 1}}]},
            "expect 有不認識的欄位",
        )
        self.assert_invalid(
            {**MINIMAL, "steps": [{"key": "h", "expect": {"selected_index": -1}}]},
            "非負整數",
        )

    def test_settings_and_source(self) -> None:
        self.assert_invalid({**MINIMAL, "driver": "weird"}, "driver 必須是")
        self.assert_invalid({**MINIMAL, "settings": {"bogus": True}}, "settings 有不認識的欄位")
        self.assert_invalid(
            {**MINIMAL, "settings": {"learning": "on"}}, "settings.learning 必須是 true/false"
        )
        self.assert_invalid(
            {**MINIMAL, "settings": {"personal_seed": "no-such-dir"}},
            "personal_seed 指向的目錄不存在",
        )
        seed = self.dir / "seed"
        seed.mkdir()
        self.assertEqual(
            editor.validate_fixture({**MINIMAL, "settings": {"personal_seed": "seed"}}, self.dir),
            [],
        )
        self.assert_invalid({**MINIMAL, "source": {"url": "https://example"}}, "source.kind")
        self.assert_invalid(
            {**MINIMAL, "source": {"kind": "wiki", "bogus": 1}}, "source 有不認識的欄位"
        )


class EditTest(TempFixture):
    def test_from_text_builds_a_skeleton(self) -> None:
        path = self.dir / "typed.json"
        code, out = run_cli("from-text", str(path), "--text", "ha chi!")
        self.assertEqual(code, 0, out)
        data = editor.load_fixture(path)
        self.assertEqual(data["name"], "typed")
        labels = [editor.step_label(step) for step in data["steps"]]
        self.assertEqual(labels, ["key:h", "key:a", "key:Space", "key:c", "key:h", "key:i", "key:!"])
        self.assertEqual(data["settings"], {})
        self.assertEqual(editor.validate_fixture(data, self.dir), [])
        self.assertEqual(run_cli("format", "--check", str(path))[0], 0)

    def test_from_text_is_explicit_about_non_ascii_and_existing_files(self) -> None:
        with self.assertRaises(editor.FixtureError) as caught:
            editor.text_to_steps("我")
        self.assertIn("ASCII", str(caught.exception))
        with self.assertRaises(editor.FixtureError):
            editor.text_to_steps("a+b")
        with self.assertRaises(editor.FixtureError):
            editor.text_to_steps("")
        path = self.dir / "typed.json"
        self.assertEqual(run_cli("from-text", str(path), "--text", "a")[0], 0)
        self.assertEqual(run_cli("from-text", str(path), "--text", "b")[0], 2)

    def test_add_insert_delete_move(self) -> None:
        path = self.write({**MINIMAL, "steps": [{"key": "a"}, {"key": "b"}]})
        code, _ = run_cli("add", str(path), "--key", "c", "--expect", '{"preedit": "c"}', "--note", "n")
        self.assertEqual(code, 0)
        self.assertEqual(
            [step.get("key") for step in editor.load_fixture(path)["steps"]], ["a", "b", "c"]
        )
        code, out = run_cli("insert", str(path), "--at", "1", "--event", '{"kind": "idle"}')
        self.assertEqual(code, 0, out)
        self.assertEqual(
            editor.step_label(editor.load_fixture(path)["steps"][1]), "event:{\"kind\":\"idle\"}"
        )
        code, _ = run_cli("delete", str(path), "--at", "0")
        self.assertEqual(code, 0)
        self.assertEqual(
            [editor.step_label(step) for step in editor.load_fixture(path)["steps"]],
            ["event:{\"kind\":\"idle\"}", "key:b", "key:c"],
        )
        code, out = run_cli("move", str(path), "--from", "2", "--to", "0")
        self.assertEqual(code, 0, out)
        self.assertEqual(
            [step.get("key") for step in editor.load_fixture(path)["steps"]], ["c", None, "b"]
        )
        self.assertEqual(editor.validate_fixture(editor.load_fixture(path), self.dir), [])

    def test_add_rejects_zero_or_multiple_actions_and_bad_json(self) -> None:
        path = self.write(MINIMAL)
        self.assertEqual(run_cli("add", str(path), "--key", "a", "--key-up", "b")[0], 2)
        self.assertEqual(run_cli("add", str(path), "--event", "{not json")[0], 2)
        self.assertEqual(run_cli("add", str(path), "--expect", "[]", "--key", "a")[0], 2)
        self.assertEqual(run_cli("delete", str(path), "--at", "5")[0], 2)
        self.assertEqual(run_cli("insert", str(path), "--at", "9", "--key", "a")[0], 2)
        self.assertEqual(run_cli("move", str(path), "--from", "0", "--to", "3")[0], 2)
        # 失敗的操作不能改到檔案。
        self.assertEqual(editor.load_fixture(path)["steps"], [{"key": "h"}])

    def test_expect_set_and_clear(self) -> None:
        path = self.write(MINIMAL)
        code, out = run_cli(
            "expect",
            str(path),
            "--at",
            "0",
            "--set",
            "preedit=ㄘ",
            "--set",
            "route=key",
            "--set",
            "navigating=true",
            "--set",
            "candidates_contain=ㄘ,只",
            "--set",
            "highlighted=0",
        )
        self.assertEqual(code, 0, out)
        step = editor.load_fixture(path)["steps"][0]
        self.assertEqual(step["expect"]["preedit"], "ㄘ")
        self.assertIs(step["expect"]["navigating"], True)
        self.assertEqual(step["expect"]["candidates_contain"], ["ㄘ", "只"])
        self.assertEqual(step["expect"]["highlighted"], 0)
        code, out = run_cli("expect", str(path), "--at", "0", "--set", "english=maybe")
        self.assertEqual(code, 2, out)
        code, _ = run_cli("expect", str(path), "--at", "0", "--json", '{"committed": "ㄘ"}')
        self.assertEqual(code, 0)
        self.assertEqual(editor.load_fixture(path)["steps"][0]["expect"], {"committed": "ㄘ"})
        code, _ = run_cli("expect", str(path), "--at", "0", "--clear")
        self.assertEqual(code, 0)
        self.assertNotIn("expect", editor.load_fixture(path)["steps"][0])

    def test_document_and_meta(self) -> None:
        path = self.write(MINIMAL)
        self.assertEqual(run_cli("document", str(path), "--set", "我")[0], 0)
        self.assertEqual(editor.load_fixture(path)["expect_document"], "我")
        self.assertEqual(run_cli("document", str(path), "--clear")[0], 0)
        self.assertNotIn("expect_document", editor.load_fixture(path))
        code, out = run_cli(
            "meta",
            str(path),
            "--name",
            "renamed",
            "--description",
            "說明",
            "--source-kind",
            "wiki",
            "--source-url",
            "https://example/wiki",
            "--source-retrieved",
            "2026-12-16",
            "--learning",
            "on",
            "--neural",
            "off",
            "--add-note",
            "第一條",
        )
        self.assertEqual(code, 0, out)
        data = editor.load_fixture(path)
        self.assertEqual(data["name"], "renamed")
        self.assertEqual(data["description"], "說明")
        self.assertEqual(data["source"]["kind"], "wiki")
        self.assertEqual(data["source"]["url"], "https://example/wiki")
        self.assertEqual(data["settings"], {"neural": False, "learning": True})
        self.assertEqual(data["notes"], ["第一條"])
        self.assertEqual(run_cli("meta", str(path), "--neural", "default")[0], 0)
        self.assertEqual(editor.load_fixture(path)["settings"], {"learning": True})
        self.assertEqual(editor.validate_fixture(editor.load_fixture(path), self.dir), [])

    def test_reordered_file_is_rewritten_to_stable_format(self) -> None:
        path = self.dir / "messy.json"
        pretty_inline = json.dumps(
            {"steps": [{"key": "h"}], "format_version": 1, "format": editor.FIXTURE_FORMAT},
            ensure_ascii=False,
        )
        path.write_text(pretty_inline, encoding="utf-8")
        code, out = run_cli("format", "--check", str(path))
        self.assertEqual(code, 1, out)
        code, out = run_cli("format", str(path))
        self.assertEqual(code, 0, out)
        self.assertEqual(run_cli("format", "--check", str(path))[0], 0)


class DisplayTest(TempFixture):
    def test_list_and_show(self) -> None:
        path = self.write(
            {
                **MINIMAL,
                "steps": [
                    {"key": "h", "expect": {"preedit": "ㄘ"}, "note": "第一鍵"},
                    {"select": 1},
                ],
                "expect_document": "8",
            }
        )
        code, out = run_cli("list", str(path))
        self.assertEqual(code, 0)
        lines = out.splitlines()
        self.assertIn("key:h", lines[0])
        self.assertIn('preedit="ㄘ"', lines[0])
        self.assertIn("# 第一鍵", lines[0])
        self.assertIn("select:1", lines[1])
        self.assertIn('expect_document="8"', lines[2])
        code, out = run_cli("show", str(path), "--step", "1")
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out), {"select": 1})
        self.assertEqual(run_cli("show", str(path), "--step", "9")[0], 2)
        code, out = run_cli("show", str(path))
        self.assertEqual(json.loads(out)["name"], "sample")

    def test_validate_cli(self) -> None:
        good = self.write(MINIMAL, "good.json")
        bad = self.dir / "bad.json"
        bad.write_text('{"format": "hachitype-replay-fixture"}', encoding="utf-8")
        code, out = run_cli("validate", str(good), str(bad))
        self.assertEqual(code, 1)
        self.assertIn(f"OK {good}", out)
        self.assertIn("FAIL", out)
        self.assertIn("format_version", out)

    def test_diff_summary(self) -> None:
        a = self.write(
            {
                **MINIMAL,
                "steps": [{"key": "h"}, {"key": "a", "expect": {"preedit": "は"}}],
            },
            "a.json",
        )
        b = self.dir / "b.json"
        left = editor.load_fixture(a)
        right = json.loads(editor.format_fixture(left))
        right["steps"][1]["expect"]["preedit"] = "ㄨ"
        right["steps"].append({"key": "Enter"})
        right["settings"] = {"learning": True}
        b.write_text(editor.format_fixture(right), encoding="utf-8")
        code, out = run_cli("diff", str(a), str(b))
        self.assertEqual(code, 0)
        self.assertIn("settings", out)
        self.assertIn("第 2 步", out)
        self.assertIn('expect.preedit："は" → "ㄨ"', out)
        self.assertIn("第 3 步新增", out)
        code, out = run_cli("diff", str(a), str(a))
        self.assertEqual(code, 0)
        self.assertIn("相同", out)


if __name__ == "__main__":
    unittest.main(verbosity=2)
