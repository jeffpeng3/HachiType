#!/usr/bin/env python3
"""找出「低頻 bigram 條件機率相對 unigram 虛高」的 pair。

用途：`docs/lm-rebuild.md` 的 shadow LM 配方目前用手工 `--bigram-exclude
藝=店` 處理 `藝|店`。這支腳本把同一件事變成可重跑的規則：對基底 LM
（`lexicon/base/lm.bin`）的每個 bigram 算

    count   = BopoMola `bigram.sjlm` 的原始整數次數（沒有列出的 pair 略過）
    p_bi    = 基底 LM 存的 P(後詞|前詞)（量化後反推）
    p_uni   = 基底 LM 的 P(後詞)
    lift    = p_bi / p_uni

並輸出 `前詞=後詞` 的清單，可直接餵給 `zh-lexmerge --bigram-exclude-file`。

規則（只從資料算，不看評測題目）：

    count < --min-count
    且 lift > --lift
    且 total(前詞) < --max-prev-total
    且 前詞、後詞各 <= --max-word-chars 個字
    且 前詞不是 --surname-file 裡的姓氏
    且（可選）合成候選不在 --lexicon-words 裡

`--lift 8`、`--max-prev-total 30000` 的由來：動機案例 `藝|店` 的
lift 是 8.42、BopoMola 前詞總次數 23,279，門檻都在它之上留一點餘量。
`total(前詞)` 是條件機率的分母；分母太小（不到 3 萬次，語料 6.17 億 token）
代表這個條件機率只靠很少的觀測撐起來，正是「低頻 pair 假高分」的來源。
`--max-word-chars 1` 把清單限制在「兩個單字詞接成兩字合成候選」的形狀，
也就是 `藝店` 這種假詞；多字詞的接合另有 unigram 支撐，先不動。
`--lexicon-words` 有給時，合成候選已經是詞庫詞的 pair 不排除——它可能有
真實詞義，砍掉 bigram 會傷到它。這些都是單一常數、對所有 pair 一致，
不是逐題挑 pair。

**姓氏保護**：前詞是常見姓氏時不排除，即使它符合上面所有條件。理由見
`docs/lm-rebuild.md` §3.2：`廖|欽`（BopoMola 14 次、lift 52.9）也會被規則
抓到，但 `廖欽` 是「姓＋名用字」的合法人名；砍掉它會讓 `ㄌㄧㄠˋ ㄑㄧㄣ`
從第 1 名掉到第 3 名（`廖親`）。姓氏清單預設是腳本同目錄的
`lm-noise-surnames.txt`（112 年內政部戶政司前 100 大姓，政府資料開放授權
條款第 1 版；詳見檔案開頭），可用 `--surname-file` 換成別份清單，
`--no-surname-protection` 只供對照實驗。只用 `p_uni(後詞)` 當罕用字門檻
無法分開人名與雜訊：`廖|欽` 的 `p_uni` 是 2.28e-5，落在清單中位數附近；
要保留它就得把 49% 的姓氏 pair 一起留在排除清單，而 `藝|店`（1.16e-4）
反而不會被排除。

`--evidence-cases` 只拿來「描述」：把已經跑好的 `bench --cases` JSON 讀進來，
標出 `前詞+後詞` 這個合成候選出現過的題目。它不參與篩選；沒有這個檔也照樣
產生同一份清單。

輸出：
  --out <path>           `前詞=後詞` 一行一對，可直接給 --bigram-exclude-file
  --evidence <path>      TSV：pair、count、p_bi、p_uni、lift、候選、題目
                         （沒有 --evidence 就不寫）

同一份輸入（base lm.bin／bigram.sjlm／參數）跑兩次，輸出逐位元組相同：
走訪順序固定，最後照 pair 的 UTF-8 位元組排序。
"""

from __future__ import annotations

import argparse
import array
import json
import struct
import sys
from pathlib import Path

LM_MAGIC = b"ZUINLM\x00\x00"
LM_VERSION = 2
SJLM_MAGIC = b"SJLM0001"
Q_RANGE = 8.0
# 與這支腳本放在一起，預設啟用姓氏保護；`--no-surname-protection` 可關閉。
DEFAULT_SURNAME_FILE = Path(__file__).with_name("lm-noise-surnames.txt")


class InputError(Exception):
    """輸入檔格式或參數錯誤。"""


def _read(path: Path) -> bytes:
    try:
        return path.read_bytes()
    except OSError as err:
        raise InputError(f"{path}：{err}") from err


class Lm:
    """`lm.bin` 的唯讀解碼（格式見 crates/ht-data/src/zh/format.rs）。"""

    def __init__(self, path: Path) -> None:
        data = _read(path)
        if len(data) < 16 or data[:8] != LM_MAGIC:
            raise InputError(f"{path}：不是 ZUINLM 檔")
        if struct.unpack_from("<I", data, 8)[0] != LM_VERSION:
            raise InputError(f"{path}：不支援的 LM 版本")
        pos = 12

        def u32() -> int:
            nonlocal pos
            value = struct.unpack_from("<I", data, pos)[0]
            pos += 4
            return value

        def take(count: int) -> bytes:
            nonlocal pos
            if count < 0 or pos + count > len(data) - 4:
                raise InputError(f"{path}：區段長度超出檔案")
            out = data[pos : pos + count]
            pos += count
            return out

        strs = take(u32())
        off = array.array("I")
        off.frombytes(take(4 * u32()))
        uni = array.array("f")
        uni.frombytes(take(4 * u32()))
        left_start = array.array("I")
        left_start.frombytes(take(4 * u32()))
        right = take(u32())
        quant = take(u32())
        if pos + 4 != len(data):
            raise InputError(f"{path}：檔尾不是單一 CRC32")
        if len(uni) != len(left_start) - 1 or len(off) != len(uni) + 1:
            raise InputError(f"{path}：索引長度不一致")
        if len(right) != 3 * len(quant):
            raise InputError(f"{path}：bigram 索引與機率長度不一致")
        try:
            self.words = [
                strs[off[i] : off[i + 1]].decode() for i in range(len(uni))
            ]
        except UnicodeDecodeError as err:
            raise InputError(f"{path}：詞表不是 UTF-8：{err}") from err
        self.uni = uni
        self.left_start = left_start
        self.right = right
        self.quant = quant
        # 3 位元組 little-endian 的後詞 ID；一次轉成 u32 方便索引。
        self.right_ids = array.array(
            "I",
            (
                right[i] | right[i + 1] << 8 | right[i + 2] << 16
                for i in range(0, len(right), 3)
            ),
        )
        self.prob = [10.0 ** (-i / 255.0 * Q_RANGE) for i in range(256)]

    def bigrams(self):
        """走訪 (前詞, 後詞, p_bi, p_uni)，順序固定為儲存順序。"""
        words = self.words
        right_ids = self.right_ids
        prob = self.prob
        uni = self.uni
        quant = self.quant
        for left, word in enumerate(words):
            for k in range(self.left_start[left], self.left_start[left + 1]):
                idx = right_ids[k]
                yield word, words[idx], prob[quant[k]], uni[idx]


class Sjlm:
    """BopoMola `bigram.sjlm` 的原始整數次數（SJLM0001）。"""

    def __init__(self, path: Path) -> None:
        data = _read(path)
        if len(data) < 8 or data[:8] != SJLM_MAGIC:
            raise InputError(f"{path}：不是 SJLM0001 檔")
        vocab_count, _tokens, _eos, _discount = struct.unpack_from("<IQQd", data, 8)
        pos = 8 + struct.calcsize("<IQQd")
        vocab: list[str] = []
        for _ in range(vocab_count):
            (length,) = struct.unpack_from("<H", data, pos)
            pos += 2
            vocab.append(data[pos : pos + length].decode())
            pos += length

        def array_of(fmt: str, size: int, count: int) -> array.array:
            nonlocal pos
            out = array.array(fmt)
            out.frombytes(data[pos : pos + size * count])
            pos += size * count
            return out

        array_of("Q", 8, vocab_count)  # unigram counts；這支腳本不用
        (contexts,) = struct.unpack_from("<I", data, pos)
        pos += 4
        ctx = array_of("I", 4, contexts)
        tot = array_of("Q", 8, contexts)  # context totals
        off = array_of("I", 4, contexts + 1)
        (entries,) = struct.unpack_from("<I", data, pos)
        pos += 4
        nxt = array_of("I", 4, entries)
        cnt = array_of("I", 4, entries)
        if pos != len(data):
            raise InputError(f"{path}：檔尾長度不符（{pos} != {len(data)}）")
        self.vocab = vocab
        self.id = {word: i for i, word in enumerate(vocab)}
        self.ctx = ctx
        self.off = off
        self.tot = tot
        self.nxt = nxt
        self.cnt = cnt

    def low_counts(self, min_count: int) -> dict[tuple[int, int], int]:
        """回傳 count < min_count 的 (前詞 ID, 後詞 ID) → 次數。"""
        out: dict[tuple[int, int], int] = {}
        for ci in range(len(self.ctx)):
            left = self.ctx[ci]
            for k in range(self.off[ci], self.off[ci + 1]):
                count = self.cnt[k]
                if count < min_count:
                    out[(left, self.nxt[k])] = count
        return out

    def prev_totals(self) -> dict[int, int]:
        """前詞 ID → BopoMola 的前詞總次數（條件機率的分母）。"""
        return {self.ctx[ci]: self.tot[ci] for ci in range(len(self.ctx))}


def load_case_candidates(path: Path) -> dict[str, list[tuple[str, int]]]:
    """`bench --cases` 的候選 → [(題目 id, 名次)]；只用來標註證據。"""
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        raise InputError(f"{path}：{err}") from err
    out: dict[str, list[tuple[str, int]]] = {}
    for case in data:
        case_id = case.get("id", "?")
        for rank, candidate in enumerate(case.get("candidates", []), start=1):
            surface = candidate.get("surface")
            if surface:
                out.setdefault(surface, []).append((case_id, rank))
    return out


def detect(
    lm: Lm,
    counts: dict[tuple[int, int], int],
    totals: dict[int, int],
    vocab_id: dict[str, int],
    min_count: int,
    lift: float,
    max_prev_total: int,
    max_word_chars: int,
    surnames: set[str] | None,
    known_words: set[str] | None,
):
    """回傳符合規則的 (前詞, 後詞, count, p_bi, p_uni, lift)。"""
    for left, right, p_bi, p_uni in lm.bigrams():
        if p_uni <= 0.0:
            continue
        ratio = p_bi / p_uni
        if ratio <= lift:
            continue
        if len(left) > max_word_chars or len(right) > max_word_chars:
            continue
        if surnames is not None and left in surnames:
            continue
        if known_words is not None and left + right in known_words:
            continue
        left_id = vocab_id.get(left)
        right_id = vocab_id.get(right)
        if left_id is None or right_id is None:
            continue
        total = totals.get(left_id)
        if total is None or total >= max_prev_total:
            continue
        count = counts.get((left_id, right_id))
        if count is None:
            continue
        yield left, right, count, p_bi, p_uni, ratio


def load_surnames(path: Path) -> set[str]:
    """讀姓氏清單：一行一個姓氏，空行與 `#` 註解略過。"""
    out: set[str] = set()
    try:
        with path.open(encoding="utf-8") as handle:
            for line in handle:
                surname = line.strip()
                if not surname or surname.startswith("#"):
                    continue
                out.add(surname)
    except OSError as err:
        raise InputError(f"{path}：{err}") from err
    if not out:
        raise InputError(f"{path}：姓氏清單是空的")
    return out


def load_known_words(path: Path) -> set[str]:
    """讀 `lexicon/words.tsv` 的詞面（第一欄）；`#` 與空行略過。"""
    out: set[str] = set()
    try:
        with path.open(encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("#"):
                    continue
                surface = line.split("\t", 1)[0]
                if surface:
                    out.add(surface)
    except OSError as err:
        raise InputError(f"{path}：{err}") from err
    return out


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--lm", required=True, type=Path, help="基底 `lexicon/base/lm.bin`")
    parser.add_argument(
        "--counts",
        required=True,
        type=Path,
        help="BopoMola `bigram.sjlm`（原始整數次數）",
    )
    parser.add_argument("--min-count", type=int, default=20, help="次數門檻（不含），預設 20")
    parser.add_argument("--lift", type=float, default=8.0, help="p_bi / p_uni 門檻（不含），預設 8")
    parser.add_argument(
        "--max-prev-total",
        type=int,
        default=30_000,
        help="前詞總次數門檻（不含），預設 30000",
    )
    parser.add_argument(
        "--max-word-chars",
        type=int,
        default=1,
        help="前詞、後詞各自的最大字數，預設 1（合成候選是兩字詞）",
    )
    parser.add_argument(
        "--lexicon-words",
        type=Path,
        help="`lexicon/words.tsv`；給定時，合成候選已是詞庫詞的 pair 不排除",
    )
    parser.add_argument(
        "--surname-file",
        type=Path,
        default=DEFAULT_SURNAME_FILE,
        help="常見姓氏清單（一行一個）；預設腳本同目錄的 lm-noise-surnames.txt",
    )
    parser.add_argument(
        "--no-surname-protection",
        action="store_true",
        help="停用姓氏保護（只供對照；會排除姓氏開頭的人名 pair）",
    )
    parser.add_argument("--out", required=True, type=Path, help="`前詞=後詞` 清單")
    parser.add_argument("--evidence", type=Path, help="附證據的 TSV")
    parser.add_argument("--evidence-cases", type=Path, help="bench --cases JSON（只標註）")
    args = parser.parse_args(argv)

    if args.min_count <= 0:
        parser.error("--min-count 要是正整數")
    if not args.lift > 0:
        parser.error("--lift 要是正數")
    if args.max_prev_total <= 0:
        parser.error("--max-prev-total 要是正整數")
    if args.max_word_chars <= 0:
        parser.error("--max-word-chars 要是正整數")

    lm = Lm(args.lm)
    sjlm = Sjlm(args.counts)
    counts = sjlm.low_counts(args.min_count)
    totals = sjlm.prev_totals()
    if args.no_surname_protection:
        surnames = None
    else:
        if not args.surname_file.is_file():
            parser.error(f"找不到姓氏清單 {args.surname_file}（或用 --no-surname-protection）")
        surnames = load_surnames(args.surname_file)
    known_words = load_known_words(args.lexicon_words) if args.lexicon_words else None
    candidates = (
        load_case_candidates(args.evidence_cases) if args.evidence_cases else None
    )

    rows = list(
        detect(
            lm,
            counts,
            totals,
            sjlm.id,
            args.min_count,
            args.lift,
            args.max_prev_total,
            args.max_word_chars,
            surnames,
            known_words,
        )
    )
    # UTF-8 位元組排序：不受 locale 影響，同輸入必得同輸出。
    rows.sort(key=lambda row: (row[0].encode(), row[1].encode()))

    args.out.parent.mkdir(parents=True, exist_ok=True)
    with args.out.open("w", encoding="utf-8", newline="\n") as handle:
        for left, right, *_ in rows:
            handle.write(f"{left}={right}\n")

    if args.evidence:
        args.evidence.parent.mkdir(parents=True, exist_ok=True)
        with args.evidence.open("w", encoding="utf-8", newline="\n") as handle:
            handle.write(
                "pair\tcount\tp_bi\tp_uni\tlift\tcandidate\tcases\n"
            )
            for left, right, count, p_bi, p_uni, ratio in rows:
                candidate = f"{left}{right}"
                if candidates and candidate in candidates:
                    where = ",".join(
                        f"{case_id}@{rank}" for case_id, rank in candidates[candidate]
                    )
                else:
                    where = ""
                handle.write(
                    f"{left}={right}\t{count}\t{p_bi:.12g}\t{p_uni:.12g}\t{ratio:.6g}\t"
                    f"{candidate}\t{where}\n"
                )

    if surnames is None:
        protection = "姓氏保護：關閉"
    else:
        protection = f"姓氏保護：{args.surname_file}（{len(surnames)} 個）"
    print(
        f"lm-noise：{len(rows)} 對（count < {args.min_count}、lift > {args.lift}；"
        f"{protection}）；寫入 {args.out}",
        file=sys.stderr,
    )
    if args.evidence:
        print(f"證據：{args.evidence}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main(sys.argv[1:]))
    except InputError as err:
        print(f"lm-noise：{err}", file=sys.stderr)
        raise SystemExit(2)
