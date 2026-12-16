#!/usr/bin/env python3
"""`ht-replay` fixture 的編輯／驗證腳本（只改 JSON，不啟動引擎、不跑 replay）。

fixture 格式見 `docs/port/replay.md`（`crates/ht-replay/src/fixture.rs` 是
權威實作）。這支腳本只用標準庫，做這幾件事：

    fixture_editor.py list <fixture>
    fixture_editor.py show <fixture> [--step N]
    fixture_editor.py add <fixture> --key TOKEN [--expect JSON] [--note TEXT]
    fixture_editor.py insert <fixture> --at N --key TOKEN ...
    fixture_editor.py delete <fixture> --at N
    fixture_editor.py move <fixture> --from A --to B
    fixture_editor.py expect <fixture> --at N --set preedit=我 --set action=consume
    fixture_editor.py document <fixture> --set TEXT | --clear
    fixture_editor.py meta <fixture> --name X --description X --learning on ...
    fixture_editor.py from-text <fixture> --text "hachi" [--name X]
    fixture_editor.py validate <fixture>...
    fixture_editor.py format <fixture>... [--check | --stdout]
    fixture_editor.py diff <fixture-a> <fixture-b>

`--at`／`--from`／`--to` 是 0 起算的 step 索引。所有寫入都用穩定格式
（鍵順序同 Rust `Fixture::to_json()`）：`format --check` 在檔案不是穩定格式
時回 1，`format` 原地重寫。

跑法（依 AGENTS.md 用 uv）：

    uv run python scripts/fixture_editor.py validate testdata/replay/*.json
    uv run python scripts/test_fixture_editor.py
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

FIXTURE_FORMAT = "hachitype-replay-fixture"
FIXTURE_VERSION = 1

# 穩定序列化的鍵順序（同 crates/ht-replay/src/fixture.rs 的欄位順序）。
FIXTURE_KEYS = [
    "format",
    "format_version",
    "name",
    "description",
    "source",
    "driver",
    "settings",
    "notes",
    "steps",
    "expect_document",
]
SOURCE_KEYS = ["kind", "url", "retrieved", "note"]
SETTINGS_KEYS = ["neural", "learning", "english", "personal_seed", "reset_personal"]
STEP_KEYS = ["key", "key_up", "probe", "event", "select", "note", "expect", "observed"]
EXPECT_KEYS = [
    "route",
    "action",
    "preedit",
    "candidates",
    "candidates_contain",
    "candidates_exclude",
    "candidates_all_literal",
    "highlighted",
    "navigating",
    "composing",
    "committed",
    "english",
    "handled",
    "revision_unchanged",
    "revision_increased",
    "document",
    "selected_index",
    "candidate_count",
    "first_choice",
    "selected",
]
OBSERVED_KEYS = [
    "route",
    "action",
    "preedit",
    "candidates",
    "candidates_all_literal",
    "highlighted",
    "navigating",
    "composing",
    "committed",
    "english",
    "handled",
    "revision",
    "document",
    "selection",
]
SELECTION_KEYS = ["index", "candidate_count", "first_choice", "selected"]
ACTION_KEYS = ["key", "key_up", "probe", "event", "select"]

# Expect 欄位的型別。
EXPECT_BOOL = {
    "candidates_all_literal",
    "navigating",
    "composing",
    "english",
    "handled",
    "revision_unchanged",
    "revision_increased",
}
EXPECT_INT = {"highlighted", "selected_index", "candidate_count"}
EXPECT_LIST = {"candidates", "candidates_contain", "candidates_exclude"}
EXPECT_STR = {"route", "action", "preedit", "committed", "document", "first_choice", "selected"}

NAMED_KEYS = {
    "enter",
    "return",
    "escape",
    "esc",
    "backspace",
    "bksp",
    "delete",
    "del",
    "tab",
    "backtab",
    "left",
    "right",
    "up",
    "down",
    "pageup",
    "pgup",
    "pagedown",
    "pgdn",
    "pagedn",
    "home",
    "end",
    "space",
    "convert",
    "nonconvert",
    "shiftleft",
    "leftshift",
    "lshift",
    "shift_l",
    "shiftright",
    "rightshift",
    "rshift",
    "shift_r",
    "control",
    "ctrl",
    "alt",
    "win",
    "super",
    "meta",
    "capslock",
    "caps",
    "numlock",
    "scrolllock",
    "kana",
}
MODIFIERS = {"shift", "ctrl", "control", "alt", "win", "super", "meta"}
EVENT_KINDS = {
    "key",
    "key_up",
    "probe",
    "focus",
    "select",
    "idle",
    "toggle",
    "composition_terminated",
    "composition_changed",
}
FIELD_CLASSES = {"normal", "private", "blocked"}
DRIVERS = {"adapter", "raw"}


class FixtureError(Exception):
    """fixture 讀寫／驗證錯誤。"""


# ---------------------------------------------------------------------------
# 讀寫與穩定格式
# ---------------------------------------------------------------------------


def load_fixture(path: Path) -> dict[str, Any]:
    """讀進一個 fixture（JSON 物件）。"""
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as err:
        raise FixtureError(f"讀不到 {path}：{err}") from err
    try:
        data = json.loads(text)
    except json.JSONDecodeError as err:
        raise FixtureError(f"{path}：JSON 解析失敗：{err}") from err
    if not isinstance(data, dict):
        raise FixtureError(f"{path}：fixture 必須是 JSON 物件")
    return data


def _ordered(obj: dict[str, Any], keys: list[str]) -> dict[str, Any]:
    """照 `keys` 的順序重排；未知的鍵排在最後（validate 會另外報錯）。"""
    out: dict[str, Any] = {}
    for key in keys:
        if key in obj:
            out[key] = obj[key]
    for key in obj:
        if key not in out:
            out[key] = obj[key]
    return out


def canonical_step(step: dict[str, Any]) -> dict[str, Any]:
    """一個 step 的穩定表示（省略預設值，鍵順序固定）。"""
    out: dict[str, Any] = {}
    for key in STEP_KEYS:
        if key not in step:
            continue
        value = step[key]
        if key == "expect":
            canonical = canonical_expect(value)
            if canonical:
                out["expect"] = canonical
        elif key == "observed":
            if value is not None:
                out["observed"] = canonical_observed(value)
        elif value is not None:
            out[key] = value
    return out


def canonical_expect(expect: dict[str, Any]) -> dict[str, Any]:
    """expect 的穩定表示：省略空清單與 false（同 Rust 的 skip_serializing_if）。"""
    if not isinstance(expect, dict):
        return expect
    out: dict[str, Any] = {}
    for key in EXPECT_KEYS:
        if key not in expect:
            continue
        value = expect[key]
        if value is None:
            continue
        if key in EXPECT_LIST and value == []:
            continue
        if key in EXPECT_BOOL and value is False:
            continue
        out[key] = value
    for key, value in expect.items():
        if key not in out and key not in EXPECT_KEYS:
            out[key] = value
    return out


def canonical_observed(observed: dict[str, Any]) -> dict[str, Any]:
    """observed（repl `--record` 記下的觀察值）的穩定表示。"""
    if not isinstance(observed, dict):
        return observed
    out: dict[str, Any] = {}
    for key in OBSERVED_KEYS:
        if key not in observed:
            continue
        value = observed[key]
        if value is None:
            continue
        if key in ("route", "action", "preedit", "document") and value == "":
            continue
        if key == "candidates" and value == []:
            continue
        if key in ("candidates_all_literal", "navigating", "composing", "english") and value is False:
            continue
        if key in ("highlighted", "revision") and value == 0:
            continue
        if key == "selection":
            selection: dict[str, Any] = {}
            for sel_key in SELECTION_KEYS:
                if sel_key in value and value[sel_key] is not None:
                    selection[sel_key] = value[sel_key]
            out["selection"] = selection
        else:
            out[key] = value
    return out


def canonical_settings(settings: dict[str, Any]) -> dict[str, Any]:
    """settings 的穩定表示：預設值（false／null）省略。"""
    if not isinstance(settings, dict):
        return settings
    out: dict[str, Any] = {}
    for key in SETTINGS_KEYS:
        if key not in settings:
            continue
        value = settings[key]
        if value is None:
            continue
        if key in ("learning", "english") and value is False:
            continue
        out[key] = value
    return out


def canonical_fixture(data: dict[str, Any]) -> dict[str, Any]:
    """整份 fixture 的穩定表示（鍵順序與省略規則同 Rust `Fixture::to_json()`）。

    `driver` 與 `settings` 在 Rust 永遠序列化（`settings` 全預設時是 `{}`），
    所以這裡也一定輸出；其他欄位沒寫就不輸出。
    """
    out: dict[str, Any] = {}
    for key in FIXTURE_KEYS:
        if key in ("driver", "settings"):
            value = data.get(key)
            if key == "driver":
                out[key] = value if value is not None else "adapter"
            else:
                out[key] = canonical_settings(value or {})
            continue
        if key not in data:
            continue
        value = data[key]
        if key in ("name", "description") and (value is None or value == ""):
            continue
        if key == "source":
            if value is None:
                continue
            source = _ordered(value, SOURCE_KEYS)
            out[key] = {k: v for k, v in source.items() if v is not None}
        elif key == "notes":
            if not value:
                continue
            out[key] = value
        elif key == "steps":
            out[key] = [canonical_step(step) for step in value]
        elif value is not None:
            out[key] = value
    return out


def format_fixture(data: dict[str, Any]) -> str:
    """穩定格式的文字（pretty JSON + 結尾換行；非 ASCII 原樣輸出）。"""
    canonical = canonical_fixture(data)
    text = json.dumps(canonical, ensure_ascii=False, indent=2)
    return text + "\n"


def save_fixture(path: Path, data: dict[str, Any]) -> None:
    path.write_text(format_fixture(data), encoding="utf-8")


# ---------------------------------------------------------------------------
# 驗證（不跑引擎）
# ---------------------------------------------------------------------------


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def validate_token(token: Any, where: str, errors: list[str]) -> None:
    """按鍵 token 的語法（同 `crates/ht-replay/src/token.rs` 的 KeyToken::parse）。"""
    if not isinstance(token, str) or token == "":
        errors.append(f"{where}：按鍵 token 必須是非空字串")
        return
    parts = token.split("+")
    if any(part == "" for part in parts):
        errors.append(f"{where}：token {token!r} 有空的部件")
        return
    key_part = parts[-1]
    for part in parts[:-1]:
        if part.lower() not in MODIFIERS:
            errors.append(f"{where}：token {token!r}：{part!r} 不是修飾鍵")
            return
    if len(key_part) == 3 and key_part.startswith("KP") and (key_part[2].isdigit() or key_part[2] == "."):
        return
    if len(key_part) == 1:
        return
    lower = key_part.lower()
    if lower in NAMED_KEYS:
        return
    if lower.startswith("f") and lower[1:].isdigit() and 1 <= int(lower[1:]) <= 24 and lower[1] != "0":
        return
    errors.append(
        f"{where}：token {token!r}：不認識的鍵名 {key_part!r}（單一字元或 Enter／Down／Space 等具名鍵）"
    )


def validate_event(event: Any, where: str, errors: list[str]) -> None:
    """`event` 欄位的形狀（host 事件的 serde 形狀）。"""
    if not isinstance(event, dict):
        errors.append(f"{where}：event 必須是物件")
        return
    kind = event.get("kind")
    if kind not in EVENT_KINDS:
        errors.append(f"{where}：event.kind 不認識：{kind!r}（可用：{', '.join(sorted(EVENT_KINDS))}）")
        return
    if kind in ("key", "key_up", "probe"):
        if "named" not in event and "text" not in event:
            errors.append(f"{where}：{kind} 事件要有 named 或 text")
        if "named" in event:
            named = event["named"]
            if isinstance(named, str):
                validate_token(named, where, errors)
            elif isinstance(named, dict):
                # Shift 的 serde 形狀：{"shift": "left"}。
                if "shift" not in named or named.get("shift") not in ("left", "right"):
                    errors.append(f"{where}：named 物件只支援 {{\"shift\": \"left\"|\"right\"}}")
            else:
                errors.append(f"{where}：named 必須是字串或 {{\"shift\": ...}}")
        if "text" in event and (not isinstance(event["text"], str) or len(event["text"]) != 1):
            errors.append(f"{where}：text 必須是單一字元的字串")
    elif kind == "focus":
        field_class = event.get("field", "normal")
        if field_class not in FIELD_CLASSES:
            errors.append(f"{where}：focus.field 必須是 {sorted(FIELD_CLASSES)} 之一")
    elif kind == "select":
        if not _is_int(event.get("revision")) or event["revision"] < 0:
            errors.append(f"{where}：select.revision 必須是非負整數")
        if not _is_int(event.get("id")):
            errors.append(f"{where}：select.id 必須是整數")
    allowed_fields = {"kind", "named", "text", "modifiers", "caps", "repeat", "source", "time_ms", "mouse"}
    if kind in ("key", "key_up", "probe"):
        for field in event:
            if field not in allowed_fields:
                errors.append(f"{where}：{kind} 事件有不認識的欄位 {field!r}")


def validate_expect(expect: Any, where: str, errors: list[str]) -> None:
    if not isinstance(expect, dict):
        errors.append(f"{where}：expect 必須是物件")
        return
    for key, value in expect.items():
        if key not in EXPECT_KEYS:
            errors.append(f"{where}：expect 有不認識的欄位 {key!r}")
            continue
        if key in EXPECT_BOOL:
            if not isinstance(value, bool):
                errors.append(f"{where}：expect.{key} 必須是 true/false")
        elif key in EXPECT_INT:
            if not _is_int(value) or value < 0:
                errors.append(f"{where}：expect.{key} 必須是非負整數")
        elif key in EXPECT_LIST:
            if not isinstance(value, list) or not all(isinstance(item, str) for item in value):
                errors.append(f"{where}：expect.{key} 必須是字串陣列")
        elif key in EXPECT_STR:
            if not isinstance(value, str):
                errors.append(f"{where}：expect.{key} 必須是字串")


def validate_step(step: Any, index: int, errors: list[str]) -> None:
    where = f"第 {index + 1} 步"
    if not isinstance(step, dict):
        errors.append(f"{where}：step 必須是物件")
        return
    for key in step:
        if key not in STEP_KEYS:
            errors.append(f"{where}：不認識的欄位 {key!r}")
    actions = [key for key in ACTION_KEYS if key in step]
    if len(actions) == 0:
        errors.append(f"{where}：必須有 key／key_up／probe／event／select 其中一個")
    elif len(actions) > 1:
        errors.append(f"{where}：key／key_up／probe／event／select 只能有一個（現在有 {', '.join(actions)}）")
    else:
        action = actions[0]
        if action in ("key", "key_up", "probe"):
            validate_token(step[action], f"{where}.{action}", errors)
        elif action == "event":
            validate_event(step[action], f"{where}.event", errors)
        elif action == "select":
            if not _is_int(step[action]) or step[action] < 0:
                errors.append(f"{where}：select 必須是非負整數索引")
    if "note" in step and not isinstance(step["note"], str):
        errors.append(f"{where}：note 必須是字串")
    if "expect" in step:
        validate_expect(step["expect"], f"{where}.expect", errors)
    if "observed" in step and not isinstance(step["observed"], dict):
        errors.append(f"{where}：observed 必須是物件")


def validate_fixture(data: dict[str, Any], base_dir: Path | None = None) -> list[str]:
    """回傳所有錯誤（空清單＝通過）。"""
    errors: list[str] = []
    if data.get("format") != FIXTURE_FORMAT:
        errors.append(f"format 應為 {FIXTURE_FORMAT!r}，實際 {data.get('format')!r}")
    if data.get("format_version") != FIXTURE_VERSION:
        errors.append(f"format_version 應為 {FIXTURE_VERSION}，實際 {data.get('format_version')!r}")
    for key in data:
        if key not in FIXTURE_KEYS:
            errors.append(f"不認識的欄位 {key!r}")
    for key in ("name", "description"):
        if key in data and not isinstance(data[key], str):
            errors.append(f"{key} 必須是字串")
    if "driver" in data and data["driver"] not in DRIVERS:
        errors.append(f"driver 必須是 {sorted(DRIVERS)} 之一，實際 {data['driver']!r}")
    if "source" in data and data["source"] is not None:
        source = data["source"]
        if not isinstance(source, dict):
            errors.append("source 必須是物件")
        else:
            if not isinstance(source.get("kind"), str) or source.get("kind") == "":
                errors.append("source.kind 必須是非空字串")
            for key in source:
                if key not in SOURCE_KEYS:
                    errors.append(f"source 有不認識的欄位 {key!r}")
                elif source[key] is not None and not isinstance(source[key], str):
                    errors.append(f"source.{key} 必須是字串")
    settings = data.get("settings", {})
    if not isinstance(settings, dict):
        errors.append("settings 必須是物件")
    else:
        for key, value in settings.items():
            if key not in SETTINGS_KEYS:
                errors.append(f"settings 有不認識的欄位 {key!r}")
            elif key == "neural":
                if value not in (True, False):
                    errors.append("settings.neural 必須是 true 或 false")
            elif key in ("learning", "english", "reset_personal"):
                if not isinstance(value, bool):
                    errors.append(f"settings.{key} 必須是 true/false")
            elif key == "personal_seed":
                if not isinstance(value, str) or value == "":
                    errors.append("settings.personal_seed 必須是非空路徑字串")
                elif base_dir is not None and not (base_dir / value).is_dir():
                    errors.append(f"settings.personal_seed 指向的目錄不存在：{base_dir / value}")
    if "notes" in data:
        if not isinstance(data["notes"], list) or not all(isinstance(n, str) for n in data["notes"]):
            errors.append("notes 必須是字串陣列")
    steps = data.get("steps")
    if not isinstance(steps, list) or len(steps) == 0:
        errors.append("steps 至少要有一項")
    else:
        for index, step in enumerate(steps):
            validate_step(step, index, errors)
    if "expect_document" in data and not isinstance(data["expect_document"], str):
        errors.append("expect_document 必須是字串")
    return errors


# ---------------------------------------------------------------------------
# 顯示
# ---------------------------------------------------------------------------


def step_label(step: dict[str, Any]) -> str:
    for key in ("key", "key_up", "probe"):
        if key in step:
            return f"{key}:{step[key]}"
    if "event" in step:
        return "event:" + json.dumps(step["event"], ensure_ascii=False, separators=(",", ":"))
    if "select" in step:
        return f"select:{step['select']}"
    return "step:?"


def list_steps(data: dict[str, Any]) -> list[str]:
    lines = []
    for index, step in enumerate(data.get("steps", [])):
        expect = canonical_expect(step.get("expect", {}))
        expect_text = " ".join(f"{k}={json.dumps(v, ensure_ascii=False)}" for k, v in expect.items())
        note = step.get("note")
        line = f"{index:>3}  {step_label(step):<24} {expect_text}"
        if note:
            line += f"  # {note}"
        lines.append(line.rstrip())
    document = data.get("expect_document")
    if document is not None:
        lines.append(f"expect_document={json.dumps(document, ensure_ascii=False)}")
    return lines


# ---------------------------------------------------------------------------
# 編輯操作
# ---------------------------------------------------------------------------


def step_from_args(args: argparse.Namespace) -> dict[str, Any]:
    """從 CLI 選項組一個 step。"""
    actions = []
    step: dict[str, Any] = {}
    if args.key is not None:
        step["key"] = args.key
        actions.append("key")
    if args.key_up is not None:
        step["key_up"] = args.key_up
        actions.append("key_up")
    if args.probe is not None:
        step["probe"] = args.probe
        actions.append("probe")
    if args.event is not None:
        try:
            step["event"] = json.loads(args.event)
        except json.JSONDecodeError as err:
            raise FixtureError(f"--event 不是合法 JSON：{err}") from err
        actions.append("event")
    if args.select is not None:
        step["select"] = args.select
        actions.append("select")
    if len(actions) != 1:
        raise FixtureError(
            "要給 --key／--key-up／--probe／--event／--select 其中剛好一個"
            f"（現在有 {len(actions)} 個）"
        )
    if args.note is not None:
        step["note"] = args.note
    if args.expect is not None:
        try:
            expect = json.loads(args.expect)
        except json.JSONDecodeError as err:
            raise FixtureError(f"--expect 不是合法 JSON：{err}") from err
        if not isinstance(expect, dict):
            raise FixtureError("--expect 必須是 JSON 物件")
        step["expect"] = expect
    return step


def add_step(data: dict[str, Any], step: dict[str, Any], at: int | None = None) -> int:
    """加一步（at 有值就插在那個索引）；回傳實際索引。"""
    steps = data.setdefault("steps", [])
    if at is None:
        steps.append(step)
        return len(steps) - 1
    if at < 0 or at > len(steps):
        raise FixtureError(f"--at {at} 超出範圍（0..{len(steps)}）")
    steps.insert(at, step)
    return at


def delete_step(data: dict[str, Any], at: int) -> dict[str, Any]:
    steps = data.get("steps", [])
    if at < 0 or at >= len(steps):
        raise FixtureError(f"--at {at} 超出範圍（0..{len(steps) - 1}）")
    return steps.pop(at)


def move_step(data: dict[str, Any], source: int, target: int) -> None:
    steps = data.get("steps", [])
    if source < 0 or source >= len(steps):
        raise FixtureError(f"--from {source} 超出範圍（0..{len(steps) - 1}）")
    if target < 0 or target > len(steps) - 1:
        raise FixtureError(f"--to {target} 超出範圍（0..{len(steps) - 1}）")
    step = steps.pop(source)
    steps.insert(target, step)


def parse_expect_value(field: str, raw: str) -> Any:
    """把 `--set field=value` 的 value 轉成型別。"""
    if field in EXPECT_BOOL:
        if raw in ("true", "false"):
            return raw == "true"
        raise FixtureError(f"--set {field}：要 true 或 false，收到 {raw!r}")
    if field in EXPECT_INT:
        try:
            value = int(raw)
        except ValueError as err:
            raise FixtureError(f"--set {field}：要整數，收到 {raw!r}") from err
        if value < 0:
            raise FixtureError(f"--set {field}：要非負整數，收到 {raw!r}")
        return value
    if field in EXPECT_LIST:
        if raw == "":
            return []
        return raw.split(",")
    if field in EXPECT_STR:
        return raw
    raise FixtureError(f"--set {field}：不認識的 expect 欄位（可用：{', '.join(EXPECT_KEYS)}）")


def set_expect(data: dict[str, Any], at: int, assignments: list[str], clear: bool) -> dict[str, Any]:
    steps = data.get("steps", [])
    if at < 0 or at >= len(steps):
        raise FixtureError(f"--at {at} 超出範圍（0..{len(steps) - 1}）")
    if clear:
        steps[at].pop("expect", None)
        return steps[at].get("expect", {})
    expect = steps[at].setdefault("expect", {})
    for item in assignments:
        if "=" not in item:
            raise FixtureError(f"--set {item!r} 要 field=value")
        field, raw = item.split("=", 1)
        expect[field] = parse_expect_value(field, raw)
    return expect


def text_to_steps(text: str) -> list[dict[str, Any]]:
    """把剪貼的文字轉成 step 骨架：只支援 ASCII 可印字元與空白。

    中文／日文要換成注音／讀音是下一條 corpus task（見
    docs/port/replay.md），這裡明確報錯，不猜。
    """
    steps = []
    for ch in text:
        if ch == " ":
            steps.append({"key": "Space"})
        elif 0x21 <= ord(ch) <= 0x7E and ch != "+":
            steps.append({"key": ch})
        elif ch == "+":
            raise FixtureError("文字裡有 '+':不要直接當按鍵 token（會被當修飾鍵分隔）")
        else:
            raise FixtureError(
                f"文字裡的 {ch!r} 不是 ASCII 可印字元：文字→按鍵的轉換（注音／讀音）留給後續 corpus task"
            )
    if not steps:
        raise FixtureError("文字是空的")
    return steps


def new_fixture_from_text(text: str, name: str) -> dict[str, Any]:
    fixture: dict[str, Any] = {
        "format": FIXTURE_FORMAT,
        "format_version": FIXTURE_VERSION,
        "name": name,
        "description": "",
        "source": {"kind": "manual"},
        "driver": "adapter",
        "settings": {"learning": False},
        "notes": [],
        "steps": text_to_steps(text),
    }
    return canonical_fixture(fixture)


# ---------------------------------------------------------------------------
# diff
# ---------------------------------------------------------------------------


def _describe_change(key: str, left: Any, right: Any) -> str:
    """一個欄位的差異；兩邊都是物件時展開到子欄位（expect／observed）。"""
    if isinstance(left, dict) and isinstance(right, dict):
        parts = []
        for sub in sorted(set(left) | set(right)):
            if left.get(sub) == right.get(sub):
                continue
            parts.append(
                f"{key}.{sub}：{json.dumps(left.get(sub), ensure_ascii=False)} → "
                f"{json.dumps(right.get(sub), ensure_ascii=False)}"
            )
        if parts:
            return "；".join(parts)
    return (
        f"{key}：{json.dumps(left, ensure_ascii=False)} → "
        f"{json.dumps(right, ensure_ascii=False)}"
    )


def fixture_diff(a: dict[str, Any], b: dict[str, Any]) -> list[str]:
    """兩份 fixture 的摘要差異（一行一條）。"""
    lines: list[str] = []
    for field in ("name", "description", "source", "driver", "settings", "notes", "expect_document"):
        if a.get(field) != b.get(field):
            lines.append(
                f"{field}：{json.dumps(a.get(field), ensure_ascii=False)} → "
                f"{json.dumps(b.get(field), ensure_ascii=False)}"
            )
    steps_a = [canonical_step(step) for step in a.get("steps", [])]
    steps_b = [canonical_step(step) for step in b.get("steps", [])]
    if len(steps_a) != len(steps_b):
        lines.append(f"steps 數量：{len(steps_a)} → {len(steps_b)}")
    for index in range(max(len(steps_a), len(steps_b))):
        if index >= len(steps_a):
            lines.append(f"第 {index + 1} 步新增：{step_label(steps_b[index])}")
            continue
        if index >= len(steps_b):
            lines.append(f"第 {index + 1} 步刪除：{step_label(steps_a[index])}")
            continue
        left, right = steps_a[index], steps_b[index]
        if left == right:
            continue
        changed = [
            key
            for key in sorted(set(left) | set(right))
            if left.get(key) != right.get(key)
        ]
        details = "；".join(
            _describe_change(key, left.get(key), right.get(key)) for key in changed
        )
        lines.append(
            f"第 {index + 1} 步（{step_label(steps_a[index])} → {step_label(steps_b[index])}）：{details}"
        )
    return lines


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _add_step_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--key", help="使用者按鍵 token（h、Enter、Shift+a…）")
    parser.add_argument("--key-up", dest="key_up", help="明確的放開事件 token")
    parser.add_argument("--probe", help="明確的 Probe 事件 token")
    parser.add_argument("--event", help="HostEvent JSON（{\"kind\":\"idle\"}…）")
    parser.add_argument("--select", type=int, help="選第幾個候選（0 起算）")
    parser.add_argument("--note", help="這一步的備註")
    parser.add_argument("--expect", help="expect JSON 物件")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="fixture_editor.py",
        description="ht-replay fixture 編輯／驗證（只改 JSON，不跑引擎）",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("list", help="每步一行摘要")
    p.add_argument("fixture")

    p = sub.add_parser("show", help="印出 fixture（或單一步）")
    p.add_argument("fixture")
    p.add_argument("--step", type=int, help="只印第 N 步（0 起算）")

    p = sub.add_parser("add", help="在最後加一步")
    p.add_argument("fixture")
    _add_step_arguments(p)

    p = sub.add_parser("insert", help="在某個索引插入一步")
    p.add_argument("fixture")
    p.add_argument("--at", type=int, required=True, help="插入位置（0 起算）")
    _add_step_arguments(p)

    p = sub.add_parser("delete", help="刪掉一步")
    p.add_argument("fixture")
    p.add_argument("--at", type=int, required=True)

    p = sub.add_parser("move", help="搬動一步")
    p.add_argument("fixture")
    p.add_argument("--from", dest="source", type=int, required=True)
    p.add_argument("--to", dest="target", type=int, required=True)

    p = sub.add_parser("expect", help="設定／清除一步的 expect")
    p.add_argument("fixture")
    p.add_argument("--at", type=int, required=True)
    p.add_argument("--set", dest="assignments", action="append", default=[], help="field=value，可重複")
    p.add_argument("--json", dest="json_expect", help="整個 expect 用 JSON 物件取代")
    p.add_argument("--clear", action="store_true", help="清除 expect")

    p = sub.add_parser("document", help="設定／清除 expect_document")
    p.add_argument("fixture")
    p.add_argument("--set", dest="document")
    p.add_argument("--clear", action="store_true")

    p = sub.add_parser("meta", help="改 metadata／settings")
    p.add_argument("fixture")
    p.add_argument("--name")
    p.add_argument("--description")
    p.add_argument("--driver", choices=sorted(DRIVERS))
    p.add_argument("--source-kind")
    p.add_argument("--source-url")
    p.add_argument("--source-retrieved")
    p.add_argument("--source-note")
    p.add_argument("--neural", choices=["on", "off", "default"])
    p.add_argument("--learning", choices=["on", "off"])
    p.add_argument("--english", choices=["on", "off"])
    p.add_argument("--personal-seed")
    p.add_argument("--reset-personal", choices=["on", "off", "default"])
    p.add_argument("--add-note", action="append", default=[])
    p.add_argument("--clear-notes", action="store_true")

    p = sub.add_parser("from-text", help="從剪貼文字建 step 骨架（新檔）")
    p.add_argument("fixture")
    p.add_argument("--text", required=True)
    p.add_argument("--name", help="fixture 名稱（預設用檔名）")

    p = sub.add_parser("validate", help="驗證 fixture（只讀 JSON）")
    p.add_argument("fixtures", nargs="+")

    p = sub.add_parser("format", help="穩定格式（預設原地重寫）")
    p.add_argument("fixtures", nargs="+")
    p.add_argument("--check", action="store_true", help="只檢查，不改檔（不是穩定格式就回 1）")
    p.add_argument("--stdout", action="store_true", help="印到 stdout，不改檔")

    p = sub.add_parser("diff", help="兩份 fixture 的摘要差異")
    p.add_argument("fixture_a")
    p.add_argument("fixture_b")

    return parser


def run(argv: list[str], out: Any = None) -> int:
    """跑 CLI；回傳結束碼。`out` 預設 sys.stdout（測試可以換 StringIO）。"""
    out = out or sys.stdout
    parser = build_parser()
    args = parser.parse_args(argv)

    def emit(line: str = "") -> None:
        print(line, file=out)

    try:
        if args.command == "list":
            data = load_fixture(Path(args.fixture))
            for line in list_steps(data):
                emit(line)
            return 0
        if args.command == "show":
            data = load_fixture(Path(args.fixture))
            if args.step is None:
                emit(format_fixture(data), )
                return 0
            steps = data.get("steps", [])
            if args.step < 0 or args.step >= len(steps):
                raise FixtureError(f"--step {args.step} 超出範圍（0..{len(steps) - 1}）")
            emit(json.dumps(canonical_step(steps[args.step]), ensure_ascii=False, indent=2))
            return 0
        if args.command in ("add", "insert"):
            path = Path(args.fixture)
            data = load_fixture(path)
            step = step_from_args(args)
            at = args.at if args.command == "insert" else None
            index = add_step(data, step, at)
            save_fixture(path, data)
            emit(f"已插入第 {index + 1} 步（{step_label(step)}）到 {path}")
            return 0
        if args.command == "delete":
            path = Path(args.fixture)
            data = load_fixture(path)
            removed = delete_step(data, args.at)
            save_fixture(path, data)
            emit(f"已刪除第 {args.at + 1} 步（{step_label(removed)}）")
            return 0
        if args.command == "move":
            path = Path(args.fixture)
            data = load_fixture(path)
            move_step(data, args.source, args.target)
            save_fixture(path, data)
            emit(f"已把第 {args.source + 1} 步搬到第 {args.target + 1} 步")
            return 0
        if args.command == "expect":
            path = Path(args.fixture)
            data = load_fixture(path)
            if args.json_expect is not None:
                if args.clear or args.assignments:
                    raise FixtureError("--json 不能與 --set／--clear 併用")
                try:
                    expect = json.loads(args.json_expect)
                except json.JSONDecodeError as err:
                    raise FixtureError(f"--json 不是合法 JSON：{err}") from err
                if not isinstance(expect, dict):
                    raise FixtureError("--json 必須是 JSON 物件")
                steps = data.get("steps", [])
                if args.at < 0 or args.at >= len(steps):
                    raise FixtureError(f"--at {args.at} 超出範圍")
                if expect:
                    steps[args.at]["expect"] = expect
                else:
                    steps[args.at].pop("expect", None)
            else:
                set_expect(data, args.at, args.assignments, args.clear)
            save_fixture(path, data)
            emit(json.dumps(canonical_step(data["steps"][args.at]), ensure_ascii=False, indent=2))
            return 0
        if args.command == "document":
            path = Path(args.fixture)
            data = load_fixture(path)
            if args.clear == (args.document is not None):
                raise FixtureError("--set TEXT 與 --clear 要剛好給一個")
            if args.clear:
                data.pop("expect_document", None)
            else:
                data["expect_document"] = args.document
            save_fixture(path, data)
            emit(f"expect_document={json.dumps(data.get('expect_document'), ensure_ascii=False)}")
            return 0
        if args.command == "meta":
            path = Path(args.fixture)
            data = load_fixture(path)
            if args.name is not None:
                data["name"] = args.name
            if args.description is not None:
                data["description"] = args.description
            if args.driver is not None:
                data["driver"] = args.driver
            source_keys = [
                ("source_kind", "kind"),
                ("source_url", "url"),
                ("source_retrieved", "retrieved"),
                ("source_note", "note"),
            ]
            for attr, key in source_keys:
                value = getattr(args, attr)
                if value is not None:
                    source = data.setdefault("source", {})
                    if key == "kind" or source.get("kind") is None:
                        source.setdefault("kind", value if key == "kind" else "manual")
                    source[key] = value
            settings = data.setdefault("settings", {})
            if args.neural is not None:
                if args.neural == "default":
                    settings.pop("neural", None)
                else:
                    settings["neural"] = args.neural == "on"
            for attr, key in (("learning", "learning"), ("english", "english")):
                value = getattr(args, attr)
                if value is not None:
                    settings[key] = value == "on"
            if args.personal_seed is not None:
                if args.personal_seed == "none":
                    settings.pop("personal_seed", None)
                else:
                    settings["personal_seed"] = args.personal_seed
            if args.reset_personal is not None:
                if args.reset_personal == "default":
                    settings.pop("reset_personal", None)
                else:
                    settings["reset_personal"] = args.reset_personal == "on"
            if args.clear_notes:
                data["notes"] = []
            if args.add_note:
                data.setdefault("notes", []).extend(args.add_note)
            save_fixture(path, data)
            emit(format_fixture(data))
            return 0
        if args.command == "from-text":
            path = Path(args.fixture)
            if path.exists():
                raise FixtureError(f"{path} 已經存在，from-text 只建新檔")
            name = args.name or path.stem
            fixture = new_fixture_from_text(args.text, name)
            save_fixture(path, fixture)
            emit(f"已建立 {path}（{len(fixture['steps'])} 步）")
            return 0
        if args.command == "validate":
            failed = 0
            for raw in args.fixtures:
                path = Path(raw)
                try:
                    data = load_fixture(path)
                except FixtureError as err:
                    emit(f"FAIL {err}")
                    failed += 1
                    continue
                errors = validate_fixture(data, path.parent)
                if errors:
                    failed += 1
                    for error in errors:
                        emit(f"FAIL {path}：{error}")
                else:
                    emit(f"OK {path}")
            return 1 if failed else 0
        if args.command == "format":
            failed = 0
            for raw in args.fixtures:
                path = Path(raw)
                data = load_fixture(path)
                text = format_fixture(data)
                if args.stdout:
                    out.write(text)
                    continue
                current = path.read_text(encoding="utf-8")
                if current == text:
                    if args.check:
                        emit(f"OK {path}（已是穩定格式）")
                    continue
                if args.check:
                    emit(f"FAIL {path}：不是穩定格式（跑 fixture_editor.py format {path}）")
                    failed += 1
                    continue
                path.write_text(text, encoding="utf-8")
                emit(f"已重寫 {path}")
            return 1 if failed else 0
        if args.command == "diff":
            left = load_fixture(Path(args.fixture_a))
            right = load_fixture(Path(args.fixture_b))
            lines = fixture_diff(left, right)
            if not lines:
                emit("（兩份 fixture 相同）")
                return 0
            for line in lines:
                emit(line)
            return 0
    except FixtureError as err:
        print(f"fixture_editor：{err}", file=sys.stderr)
        return 2
    raise AssertionError(f"未處理的命令 {args.command}")


def main() -> int:
    return run(sys.argv[1:])


if __name__ == "__main__":
    sys.exit(main())
