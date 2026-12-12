#!/usr/bin/env python3
"""`scripts/lm-noise.py` 的最小單元測試；用合成檔驗證格式與規則。

跑法：python3 scripts/test_lm_noise.py
"""

from __future__ import annotations

import binascii
import importlib.util
import math
import struct
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("lm-noise.py")
spec = importlib.util.spec_from_file_location("lm_noise", SCRIPT)
lm_noise = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(lm_noise)


def build_lm(unigrams: list[tuple[str, float]], bigrams: list[tuple[str, str, float]]) -> bytes:
    """照 crates/ht-data/src/zh/encode.rs 的 `encode_lm` 造最小合法 `lm.bin`。"""
    unigrams = sorted(unigrams)
    words = [word for word, _ in unigrams]
    strs = "".join(words).encode()
    off = []
    cursor = 0
    for word in words:
        off.append(cursor)
        cursor += len(word.encode())
    off.append(cursor)

    pairs = sorted(
        bigrams, key=lambda item: (words.index(item[0]), words.index(item[1]))
    )
    left_start = []
    right = bytearray()
    quant = bytearray()
    count = 0
    for word in words:
        left_start.append(count)
        for left, target, probability in pairs:
            if left != word:
                continue
            target_id = words.index(target)
            right += bytes(
                [target_id & 0xFF, (target_id >> 8) & 0xFF, (target_id >> 16) & 0xFF]
            )
            q = -math.log10(probability) / 8.0 * 255.0
            quant.append(round(min(max(q, 0.0), 255.0)))
            count += 1
    left_start.append(count)

    body = bytearray(lm_noise.LM_MAGIC)
    body += struct.pack("<I", lm_noise.LM_VERSION)

    def u32s(values):
        body.extend(struct.pack("<I", len(values)))
        for value in values:
            body.extend(struct.pack("<I", value))

    def f32s(values):
        body.extend(struct.pack("<I", len(values)))
        for value in values:
            body.extend(struct.pack("<f", value))

    def raw(values: bytes):
        body.extend(struct.pack("<I", len(values)))
        body.extend(values)

    raw(strs)
    u32s(off)
    f32s([probability for _, probability in unigrams])
    u32s(left_start)
    raw(bytes(right))
    raw(bytes(quant))
    return bytes(body) + struct.pack("<I", binascii.crc32(body) & 0xFFFFFFFF)


def build_sjlm(
    vocab: list[str],
    contexts: list[tuple[int, int, list[tuple[int, int]]]],
) -> bytes:
    """造最小 `bigram.sjlm`：contexts = (前詞 id, 前詞總次數, [(後詞 id, 次數)])。"""
    body = bytearray(lm_noise.SJLM_MAGIC)
    body += struct.pack("<IQQd", len(vocab), 1000, 0, 0.5)
    for word in vocab:
        encoded = word.encode()
        body += struct.pack("<H", len(encoded)) + encoded
    for _ in vocab:
        body += struct.pack("<Q", 0)
    body += struct.pack("<I", len(contexts))
    for left, _, _ in contexts:
        body += struct.pack("<I", left)
    for _, total, _ in contexts:
        body += struct.pack("<Q", total)
    cursor = 0
    for _, _, entries in contexts:
        body += struct.pack("<I", cursor)
        cursor += len(entries)
    body += struct.pack("<I", cursor)
    entries = [entry for _, _, rows in contexts for entry in rows]
    body += struct.pack("<I", len(entries))
    for right, _ in entries:
        body += struct.pack("<I", right)
    for _, count in entries:
        body += struct.pack("<I", count)
    return bytes(body)


class LmNoiseTest(unittest.TestCase):
    def test_detects_rare_high_lift_pair_only(self):
        # 詞表必須排序；p_uni 故意讓 店 很低，lift 才會超過 8。
        unigrams = [
            ("不", 0.01),
            ("店", 1e-4),
            ("藝", 4.5e-5),
            ("好", 0.01),
        ]
        bigrams = [
            ("藝", "店", 9.7e-4),  # 低頻、lift 8.4、前詞總次數 23279
            ("好", "店", 9.0e-3),  # lift 90，但次數 100 不低頻
        ]
        vocab = ["不", "店", "藝", "好"]
        contexts = [
            (2, 23279, [(1, 10)]),  # 藝 -> 店
            (3, 90000, [(1, 100)]),  # 好 -> 店
        ]
        with tempfile.TemporaryDirectory() as tmp:
            lm_path = Path(tmp) / "lm.bin"
            counts_path = Path(tmp) / "bigram.sjlm"
            lm_path.write_bytes(build_lm(unigrams, bigrams))
            counts_path.write_bytes(build_sjlm(vocab, contexts))

            lm = lm_noise.Lm(lm_path)
            sjlm = lm_noise.Sjlm(counts_path)
            rows = list(
                lm_noise.detect(
                    lm,
                    sjlm.low_counts(20),
                    sjlm.prev_totals(),
                    sjlm.id,
                    min_count=20,
                    lift=8.0,
                    max_prev_total=30_000,
                    max_word_chars=1,
                    surnames=None,
                    known_words=None,
                )
            )
            self.assertEqual([(left, right) for left, right, *_ in rows], [("藝", "店")])

    def test_known_word_filter_and_deterministic_output(self):
        unigrams = [("店", 1e-4), ("藝", 4.5e-5)]
        bigrams = [("藝", "店", 9.7e-4)]
        vocab = ["店", "藝"]
        contexts = [(1, 23279, [(0, 10)])]
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            lm_path = tmp / "lm.bin"
            counts_path = tmp / "bigram.sjlm"
            words_path = tmp / "words.tsv"
            lm_path.write_bytes(build_lm(unigrams, bigrams))
            counts_path.write_bytes(build_sjlm(vocab, contexts))
            words_path.write_text("# 詞庫\n藝店\tㄧˋ ㄉㄧㄢˋ\tprimary\ty\tmcbopomofo\n", encoding="utf-8")

            out1 = tmp / "a.txt"
            out2 = tmp / "b.txt"
            argv = [
                "--lm",
                str(lm_path),
                "--counts",
                str(counts_path),
                "--lexicon-words",
                str(words_path),
            ]
            lm_noise.main(argv + ["--out", str(out1)])
            lm_noise.main(argv + ["--out", str(out2)])
            self.assertEqual(out1.read_bytes(), out2.read_bytes())
            self.assertEqual(out1.read_text(encoding="utf-8"), "", "已知詞的合成候選不排除")

    def _surname_lm(self, tmp: Path) -> tuple[Path, Path]:
        # 廖|欽：count 14、lift 52.9；藝|店：count 10、lift 8.42。
        unigrams = [
            ("店", 1.15523173008e-4),
            ("廖", 1e-4),
            ("欽", 2.28346179938e-5),
            ("藝", 4.5e-5),
        ]
        bigrams = [
            ("廖", "欽", 0.0012087957967),
            ("藝", "店", 0.000973274386158),
        ]
        vocab = ["店", "廖", "欽", "藝"]
        contexts = [
            (1, 20_000, [(2, 14)]),
            (3, 23_279, [(0, 10)]),
        ]
        lm_path = tmp / "lm.bin"
        counts_path = tmp / "bigram.sjlm"
        lm_path.write_bytes(build_lm(unigrams, bigrams))
        counts_path.write_bytes(build_sjlm(vocab, contexts))
        return lm_path, counts_path

    def test_surname_prev_is_protected(self):
        with tempfile.TemporaryDirectory() as tmp:
            lm_path, counts_path = self._surname_lm(Path(tmp))
            lm = lm_noise.Lm(lm_path)
            sjlm = lm_noise.Sjlm(counts_path)
            rows = list(
                lm_noise.detect(
                    lm,
                    sjlm.low_counts(20),
                    sjlm.prev_totals(),
                    sjlm.id,
                    min_count=20,
                    lift=8.0,
                    max_prev_total=30_000,
                    max_word_chars=1,
                    surnames={"廖"},
                    known_words=None,
                )
            )
            self.assertEqual([(left, right) for left, right, *_ in rows], [("藝", "店")])

    def test_surname_file_cli_and_opt_out(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            lm_path, counts_path = self._surname_lm(tmp)
            surname_path = tmp / "surnames.txt"
            surname_path.write_text("# 常見姓氏\n\n廖\n", encoding="utf-8")
            argv = ["--lm", str(lm_path), "--counts", str(counts_path)]
            protected = tmp / "protected.txt"
            lm_noise.main(
                argv + ["--surname-file", str(surname_path), "--out", str(protected)]
            )
            self.assertEqual(protected.read_text(encoding="utf-8"), "藝=店\n")
            unprotected = tmp / "unprotected.txt"
            lm_noise.main(
                argv + ["--no-surname-protection", "--out", str(unprotected)]
            )
            self.assertEqual(
                unprotected.read_text(encoding="utf-8"), "廖=欽\n藝=店\n"
            )

    def test_load_surnames_skips_comments_and_blanks(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "surnames.txt"
            path.write_text("# 註解\n\n廖\n余\n", encoding="utf-8")
            self.assertEqual(lm_noise.load_surnames(path), {"廖", "余"})

    def test_default_surname_list_covers_the_motivating_names(self):
        surnames = lm_noise.load_surnames(lm_noise.DEFAULT_SURNAME_FILE)
        self.assertTrue({"廖", "余", "陳", "林"} <= surnames)


if __name__ == "__main__":
    unittest.main()
