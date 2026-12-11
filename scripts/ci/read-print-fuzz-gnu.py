#!/usr/bin/env python3
"""Bounded, attested GNU read/print/format comparison; candidates are report-only.

Cases are public Elisp reader syntax, a format spec, and print-variable
bindings. Both editors evaluate the same form: `(read INPUT)`,
`prin1-to-string` of that object under those bindings, and `(format SPEC
object)`. No snapshots are read or refreshed. Python >=3.11.

A bad oracle, a dead process, a missing marker, or a malformed record leaves
the report `INCOMPLETE_*` and a non-zero exit. Semantic differences are
`SEMANTIC_CANDIDATE` inside a `COMPLETE_REPORT_ONLY` report. `result.json`
records the seed and per-class equivalent/candidate counts.

The outer `prin1` of the record uses its own escape bindings, so a case that
turns escaping off cannot break the one-line record. Circular syntax forces
`print-circle` on, because printing a cycle without it does not return.

Required arguments: --editor, --oracle, --manifest, --output-dir. The output
directory must not already exist. The report records editor_git_commit from
the editor binary's `--version` output (`Git commit:`), not from the source
tree HEAD.

Example:
  python3 scripts/ci/read-print-fuzz-gnu.py \\
    --editor target/release-fast/neomacs \\
    --oracle "$ORACLE/bin/emacs" \\
    --manifest "$ORACLE/share/gnu-emacs-oracle/build-manifest" \\
    --runtime-root . \\
    --output-dir "$OUT" \\
    --budget-secs 1200 --cases 5000 --seed 5387313 --process-timeout-secs 10

Source notes, GNU Emacs 31.1 `src/lread.c` and `src/print.c` at the pinned
mirror commit. `1.` is an integer. A NaN payload is the leading integer of
`Ne+NaN`. `#(` is a propertized string. `#_` reads a symbol without
shorthand expansion. A char-table needs 68 slots (`CHAR_TABLE_STANDARD_SLOTS`,
confirmed by reading 66, 67, 68, and 69 nils on the attested oracle). In
strings, `\\ ` and a backslash-newline produce no character, and `\\x` stops
at the first non-hex digit.
"""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import random
import re
import signal
import subprocess
import time
import tomllib

SEED = 0x523431
BEGIN = b"READ_PRINT_RESULT_BEGIN\n"
END = b"\nREAD_PRINT_RESULT_END\n"
CLASSES = ("number", "string", "symbol", "character", "structure", "print", "format")
# number and string are the classes the first campaign under-sampled.
WEIGHTS = (("number", 6), ("string", 6), ("symbol", 4), ("character", 4),
           ("structure", 4), ("print", 3), ("format", 3))
FORMAT_LETTERS = ("s", "S", "d", "o", "x", "X", "c", "e", "f", "g")
NUMERIC_LETTERS = frozenset("doxXcefg")
CIRCLE = re.compile(r"#\d+[=#]")
CHAR_TABLE = "#^[" + " ".join(["nil"] * 68) + "]"
BAD_CHAR_TABLE = "#^[" + " ".join(["nil"] * 66) + "]"
SUB_CHAR_TABLE = "#^^[1 0 " + " ".join(["nil"] * 16) + "]"
DEEP = "(" * 40 + "1" + ")" * 40
DEFAULT_PRINT = {
    "print-escape-newlines": True,
    "print-escape-control-characters": True,
    "print-escape-multibyte": False,
    "print-circle": False,
    "print-quoted": True,
    "print-integers-as-characters": False,
    "print-gensym": True,
    "print-length": None,
    "print-level": None,
    "float-output-format": None,
}
FLOAT_FORMATS = (None, "%.0f", "%.0e", "%.3f", "%.6e", "%.6g")
SHORTHAND_ALIST = '(("s-" . "neomacs-fuzz-"))'


def descriptor(path):
    path = Path(path).resolve(strict=True)
    return {"path": str(path), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "bytes": path.stat().st_size}


def save(path, value):
    path.write_text(json.dumps(value, ensure_ascii=True, indent=2) + "\n")


def lisp_string(text):
    return "(string" + "".join(f" {ord(c)}" for c in text) + ")"


def digits(value, base):
    alphabet = "0123456789abcdefghijklmnopqrstuvwxyz"
    if value == 0:
        return "0"
    parts = []
    number = value
    while number:
        number, remainder = divmod(number, base)
        parts.append(alphabet[remainder])
    return "".join(reversed(parts))


def print_settings(syntax, overrides=None):
    settings = dict(DEFAULT_PRINT)
    if overrides:
        settings.update(overrides)
    if CIRCLE.search(syntax):
        settings["print-circle"] = True
    return settings


def make_case(kind, syntax, spec, origin, overrides=None, shorthand=False):
    return {
        "class": kind,
        "syntax": syntax,
        "format": spec,
        "print": print_settings(syntax, overrides),
        "shorthand": bool(shorthand),
        "origin": origin,
    }


def representative():
    """One case for every syntax the campaign is required to exercise."""
    rows = []

    def add(kind, syntax, spec="%S", **kwargs):
        rows.append(make_case(kind, syntax, spec, "representative", **kwargs))

    for syntax, spec in (
            ("0", "%d"), ("-1", "%d"), ("+42", "%5d"), ("+0", "%d"),
            ("1.", "%s"), ("1.0", "%s"), (".5", "%e"), ("-.5", "%+e"), ("+.5", "%g"),
            ("1e5", "%g"), ("1.e5", "%g"), ("+1e5", "%e"), ("1.5e-3", "%.4e"),
            ("1.0e+0", "%f"), ("1.0e-1", "%g"), ("1.0e+308", "%g"), ("1.0e+309", "%g"),
            ("1.0e-400", "%g"),
            ("-0.0", "%g"), ("1.0e+INF", "%g"), ("-1.0e+INF", "%e"),
            ("0.0e+NaN", "%g"), ("-0.0e+NaN", "%g"), ("1.0e+NaN", "%g"),
            ("42e+NaN", "%g"), ("-7.0e+NaN", "%g"),
            ("#b1010", "%d"), ("#o755", "%o"), ("#x2a", "%x"), ("#X2A", "%X"),
            ("#24r10", "%d"), ("#24R10", "%d"), ("#x-10", "%d"), ("#x+10", "%d"),
            ("2305843009213693951", "%d"), ("2305843009213693952", "%d"),
            ("#x4000000000000000", "%x"),
            ("999999999999999999999999999999", "%d")):
        add("number", syntax, spec)
    for syntax in (
            '"abc"', r'"\N{LATIN SMALL LETTER A}"', r'"\u00e9"', r'"\U000000E9"',
            r'"\x41\ "', r'"\x41 "', r'"\101"', r'"\377"', r'"\000"', r'"\s"',
            r'"\C-a"', '"a\\nb"', '"\\"\\\\"', '"éあ"',
            '#("abc" 0 1 (face bold))', '#("ab" 0 2 (a b))'):
        add("string", syntax, "%S")
    for syntax in ("foo", "t", "nil", "##", r"\1", r"a\ b", r"\?", r"\#",
                   "#:x", "#:foo", "#_foo", "#_", "s-a"):
        add("symbol", syntax, "%S")
    add("symbol", "s-a", "%S", shorthand=True)
    add("symbol", "#_s-a", "%S", shorthand=True)
    for syntax in (r"?a", r"?\n", r"?\C-a", r"?\M-a", r"?\C-\M-x", r"?\C-\M-\S-x",
                   r"?\^?", r"?\d", r"?\N{LATIN SMALL LETTER A}", r"?\u00e9",
                   r"?\U0001F600", "?あ", r"?\Mx", r"?\N{NOT_A_NAME}", r"?\u12"):
        add("character", syntax, "%S")
    for syntax in ("()", "(a . b)", "(a b . c)", "(a b c)", "[1 2]",
                   "#1=(a . #1#)", "#1=[#1#]",
                   "#s(hash-table size 2 test eq data (a 1))",
                   "#s(hash-table test equal weakness key purecopy t data (a 1))",
                   "#s(foo 1 2)", '#&8"\\x0f"', '#&0""', DEEP, CHAR_TABLE,
                   SUB_CHAR_TABLE, BAD_CHAR_TABLE, "'foo", "#'car"):
        add("structure", syntax, "%S")
    quote = "'(a)"
    varied = (
        ("print-escape-newlines", False, r'"a\nb"'),
        ("print-escape-newlines", True, r'"a\nb"'),
        ("print-escape-control-characters", False, r'"\C-a"'),
        ("print-escape-control-characters", True, r'"\C-a"'),
        ("print-escape-multibyte", False, '"é"'),
        ("print-escape-multibyte", True, '"é"'),
        ("print-circle", True, "(a a)"),
        ("print-quoted", False, quote),
        ("print-quoted", True, quote),
        ("print-integers-as-characters", True, "65"),
        ("print-integers-as-characters", False, "65"),
        ("print-gensym", False, "#:z"),
        ("print-gensym", True, "#:z"),
        ("print-length", 2, "(a b c d)"),
        ("print-level", 2, "((((1))))"),
        ("float-output-format", "%.2f", "1.5"),
        ("float-output-format", None, "-0.0"),
    )
    for name, value, syntax in varied:
        add("print", syntax, "%S", overrides={name: value})
    for syntax, spec in (
            ("hi", "%s"), ("hi", "%1$s"), ("hi", "%-8S"), ("hi", "%.2s"),
            ("42", "%d"), ("42", "%#x"), ("42", "%+08d"), ("42", "% 5d"),
            ("42", "%o"), ("42", "%X"), ("65", "%c"),
            ("1.5", "%e"), ("1.5", "%f"), ("1.5", "%.0f"), ("1.5", "%+08.2g"),
            ("-0.0", "%g"), ("hi", "%q"), ("hi", "%"), ("hi", "%2$s"),
            ("hi", "%.e"), ("65", "%1$c")):
        add("format", syntax, spec)
    missing = set(CLASSES) - {row["class"] for row in rows}
    if missing:
        raise RuntimeError(f"representative set missed classes: {sorted(missing)}")
    return rows


REPRESENTATIVE = representative()


def pick_class(rng):
    roll = rng.randrange(sum(weight for _, weight in WEIGHTS))
    cursor = 0
    for name, weight in WEIGHTS:
        cursor += weight
        if roll < cursor:
            return name
    raise RuntimeError("weight table did not cover the roll")


def gen_number(rng):
    kind = rng.randrange(8)
    if kind == 0:
        base = rng.choice((2, 8, 16, 24, 36))
        prefix = {2: "#b", 8: "#o", 16: "#x", 24: "#24r", 36: "#36r"}[base]
        if rng.randrange(4) == 0:
            prefix = prefix.upper()
        sign = rng.choice(("", "+", "-"))
        return f"{prefix}{sign}{digits(rng.randrange(0, 4096), base)}"
    if kind == 1:
        huge = (1 << 61) + rng.randrange(0, 50)
        if rng.getrandbits(1):
            huge = -huge
        return str(huge)
    if kind == 2:
        payload = rng.choice((0, 1, 7, 42, 123456789))
        sign = "-" if rng.getrandbits(1) else ""
        return f"{sign}{payload}.0e+NaN"
    if kind == 3:
        return rng.choice(("-0.0", "0.0", "1.0e+INF", "-1.0e+INF",
                            "1.", "1.0", ".5", "-.5", "+.5"))
    if kind == 4:
        exponent = rng.choice((0, 1, -1, 5, -5, 308, 309, -320, -400, 999))
        sign = "-" if rng.getrandbits(1) else ""
        return f"{sign}1.0e{exponent:+d}" if exponent < 0 or rng.getrandbits(1) else f"{sign}1e{exponent}"
    if kind == 5:
        return rng.choice(("1e5", "1.e5", "+1e5", "1.5e-3", "+42", "-0", "+0"))
    width = rng.choice((61, 62, 64, 96))
    return "#x" + ("-" if rng.getrandbits(1) else "") + "1" + ("0" * (width // 4))


def gen_string(rng):
    kind = rng.randrange(7)
    if kind == 0:
        name = rng.choice(("LATIN SMALL LETTER A", "DIGIT ONE", "NOT_A_NAME"))
        return f'"\\N{{{name}}}"'
    if kind == 1:
        code = rng.choice((0xE9, 0x41, 0x1F600, 0x0))
        return f'"\\u{code:04x}"' if code <= 0xFFFF else f'"\\U{code:08x}"'
    if kind == 2:
        hexits = digits(rng.randrange(0, 256), 16)
        tail = rng.choice((r"\ ", " ", "Z"))
        return f'"\\x{hexits}{tail}"'
    if kind == 3:
        return '"\\' + rng.choice(("0", "00", "000", "1", "101", "377")) + '"'
    if kind == 4:
        body = "".join(rng.choice("ab\n\\\"éあ\x00") for _ in range(rng.randrange(4)))
        return '"' + body.replace("\\", "\\\\").replace('"', '\\"') + '"'
    if kind == 5:
        return rng.choice(('#("abc" 0 1 (face bold))', '#("ab" 0 2 (a b))',
                            '#("x" 0 1 (k v))'))
    return rng.choice((r'"\377"', r'"\000"', r'"\s"', r'"\C-a"', '"éあ"'))


def gen_symbol(rng):
    kind = rng.randrange(6)
    if kind == 0:
        return rng.choice(("##", "#_", "#:x", "#:foo", "#_foo", "#_s-a"))
    if kind == 1:
        return "\\" + rng.choice(("1", "?", " ", "#", ";", "'", "`", "a"))
    if kind == 2:
        return "a\\" + rng.choice((" ", "b", "1"))
    if kind == 3:
        return rng.choice(("s-a", "s-b", "foo", "t", "nil"))
    atom = rng.choice(("a", "b", "foo", "é"))
    return "\\" + atom if rng.getrandbits(1) else atom


def gen_character(rng):
    return rng.choice((
        r"?a", r"?\n", r"?\C-a", r"?\M-a", r"?\C-\M-x", r"?\C-\M-\S-x",
        r"?\^?", r"?\d", r"?\N{LATIN SMALL LETTER A}", r"?\u00e9",
        r"?\U0001F600", "?あ", r"?\Mx", r"?\S", r"?\N{NOT_A_NAME}", r"?\u12",
        r"?\C-\M", r"?\H-a", r"?\A-\s-x"))


def gen_structure(rng):
    kind = rng.randrange(8)
    if kind == 0:
        depth = rng.randrange(4, 41)
        return "(" * depth + rng.choice(("1", "a", "()")) + ")" * depth
    if kind == 1:
        return rng.choice(("(a . b)", "(a b . c)", "(a b c)", "()", "(a)", "((a) . b)"))
    if kind == 2:
        test = rng.choice(("eq", "eql", "equal"))
        weakness = rng.choice(("nil", "key", "value", "key-and-value"))
        pure = rng.choice(("t", "nil"))
        return (f"#s(hash-table test {test} weakness {weakness} "
                f"purecopy {pure} data (a 1 b 2))")
    if kind == 3:
        return rng.choice(("#s(foo)", "#s(foo 1)", "#s(foo 1 2)", "#s(bar x y)"))
    if kind == 4:
        bits = rng.choice((0, 1, 8, 9))
        nbytes = (bits + 7) // 8
        payload = "".join(f"\\{digits(rng.randrange(0, 256), 8).zfill(3)}" for _ in range(nbytes))
        return f'#&{bits}"{payload}"'
    if kind == 5:
        shape = rng.choice(("(a . #1#)", "[#1#]", "(#1# #1#)", "(a #2=(b . #2#) . #1#)"))
        return "#1=" + shape
    if kind == 6:
        return rng.choice((CHAR_TABLE, SUB_CHAR_TABLE, BAD_CHAR_TABLE, "[1 2]", "#'car", "'foo"))
    width = rng.randrange(3)
    return "(" + " ".join(rng.choice(("a", "b", "1")) for _ in range(width)) + ")"


def gen_print(rng):
    syntax = rng.choice((r'"a\nb"', r'"\C-a"', '"é"', "65", "10", "-0.0", "1.5",
                         "'(a)", "#:z", "(a b c d)", "((((1))))", "(a a)"))
    name = rng.choice((
        "print-escape-newlines", "print-escape-control-characters",
        "print-escape-multibyte", "print-quoted", "print-integers-as-characters",
        "print-gensym", "print-length", "print-level", "float-output-format"))
    if name in ("print-length", "print-level"):
        value = rng.choice((None, 0, 1, 2, 4))
    elif name == "float-output-format":
        value = rng.choice(FLOAT_FORMATS)
    else:
        value = bool(rng.getrandbits(1))
    return syntax, {name: value}


def gen_format(rng):
    if rng.randrange(6) == 0:
        spec = rng.choice(("%q", "%", "%1$", "%2$s", "%.e", "%+", "%#q", "%%", "%1$q"))
        return rng.choice(("hi", "42", "1.5", "65")), spec
    letter = rng.choice(FORMAT_LETTERS)
    flag = rng.choice(("", "+", " ", "0", "-", "#", "+0", "-#", " #", "0#"))
    width = rng.choice(("", "0", "1", "4", "8"))
    precision = rng.choice(("", ".0", ".1", ".2", ".6"))
    field = "%1$" if rng.randrange(4) == 0 else "%"
    spec = f"{field}{flag}{width}{precision}{letter}"
    if letter in NUMERIC_LETTERS and rng.randrange(5) != 0:
        syntax = rng.choice(("0", "-1", "42", "65", "1.5", "-0.0", "1.0e+INF", "1.0e+NaN"))
    else:
        syntax = rng.choice(("hi", "42", "'foo", "65", '"ab"', "1.5"))
    return syntax, spec


def seeded_case(rng):
    kind = pick_class(rng)
    shorthand = False
    overrides = None
    spec = "%S"
    if kind == "number":
        syntax = gen_number(rng)
        spec = rng.choice(("%s", "%S", "%d", "%x", "%g", "%e"))
    elif kind == "string":
        syntax = gen_string(rng)
    elif kind == "symbol":
        syntax = gen_symbol(rng)
        shorthand = syntax.startswith("s-") and rng.getrandbits(1) == 1
    elif kind == "character":
        syntax = gen_character(rng)
    elif kind == "structure":
        syntax = gen_structure(rng)
    elif kind == "print":
        syntax, overrides = gen_print(rng)
    else:
        syntax, spec = gen_format(rng)
    return make_case(kind, syntax, spec, "seeded", overrides, shorthand)


def cases(count, seed=SEED, skip_representative=False):
    minimum = 0 if skip_representative else len(REPRESENTATIVE)
    if count < minimum:
        raise ValueError(f"--cases must be >= {minimum} (full representative set)")
    result = [] if skip_representative else [dict(row) for row in REPRESENTATIVE]
    rng = random.Random(seed)
    while len(result) < count:
        result.append(seeded_case(rng))
    for row in result:
        row["seed"] = seed
    return result


def class_counts(rows):
    counts = {name: {"equivalent": 0, "candidates": 0, "other": 0} for name in CLASSES}
    for row in rows:
        bucket = counts.setdefault(row.get("class", "?"),
                                   {"equivalent": 0, "candidates": 0, "other": 0})
        if row.get("status") == "EQUIVALENT":
            bucket["equivalent"] += 1
        elif row.get("status") == "SEMANTIC_CANDIDATE":
            bucket["candidates"] += 1
        else:
            bucket["other"] += 1
    return counts


def elisp_value(value):
    if value is None or value is False:
        return "nil"
    if value is True:
        return "t"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, str):
        return lisp_string(value)
    raise TypeError(f"cannot emit print setting {value!r}")


def form(case):
    source = lisp_string(case["syntax"])
    spec = lisp_string(case["format"])
    settings = case["print"]
    bindings = "\n".join(
        f"        ({name} {elisp_value(settings[name])})"
        for name in DEFAULT_PRINT)
    shorthands = f"'{SHORTHAND_ALIST}" if case.get("shorthand") else "nil"
    # let* is required. A plain let evaluates every init form before any
    # binding is visible, so (read input) signalled void-variable on both
    # editors and the records matched without reading. The inner let is the
    # print configuration under test. The outer prin1 keeps the record on
    # one line even when that configuration does not.
    return f""";; -*- lexical-binding: t; -*-
(let* ((coding-system-for-write 'utf-8-unix)
      (read-symbol-shorthands {shorthands})
      (input {source}) (spec {spec})
      (outcome
       (condition-case err
           (let (
{bindings})
             (let* ((object (read input))
                    (printed (prin1-to-string object))
                    (formatted
                     (condition-case ferr
                         (format spec object)
                       (error (list 'format-error ferr)))))
               (list 'ok printed formatted)))
         (error (list 'error err)))))
  (let ((print-length nil) (print-level nil) (print-circle t)
        (print-escape-newlines t) (print-escape-control-characters t)
        (print-gensym t))
    (princ "READ_PRINT_RESULT_BEGIN\\n")
    (prin1 outcome)
    (princ "\\nREAD_PRINT_RESULT_END\\n")))
"""


def parse_editor_git_commit(version_text):
    """Return `(commit, dirty)` from a Neomacs `--version` listing."""
    for line in version_text.splitlines():
        prefix = "Git commit: "
        if not line.startswith(prefix):
            continue
        rest = line[len(prefix):]
        dirty = rest.endswith(" (dirty)")
        revision = rest[: -len(" (dirty)")] if dirty else rest
        hexadecimal = len(revision) in (40, 64) and all(
            character in "0123456789abcdefABCDEF" for character in revision)
        if revision != "unknown" and not hexadecimal:
            raise ValueError(f"unrecognized editor git commit line: {line}")
        return revision, dirty
    raise ValueError("editor --version did not report a Git commit")


def record(stdout):
    if stdout.count(BEGIN) != 1 or stdout.count(END) != 1:
        raise ValueError("missing or duplicate result markers")
    before, tail = stdout.split(BEGIN)
    value, after = tail.split(END)
    if before.strip() or after.strip() or not value or b"\n" in value:
        raise ValueError("unexpected output outside one result record")
    outcome = value.decode("utf-8", errors="strict")
    if not outcome.startswith(("(ok ", "(error ")) or not outcome.endswith(")"):
        raise ValueError("expected a complete ok or error outcome")
    return outcome


def command(argv, directory, env, deadline, process_timeout):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("total budget exhausted before process launch")
    started = time.monotonic()
    receipt = {"argv": argv, "cwd": str(directory), "status": "INFRASTRUCTURE_ERROR"}
    stdout = stderr = b""
    try:
        with subprocess.Popen(argv, cwd=directory, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              start_new_session=True) as child:
            try:
                stdout, stderr = child.communicate(timeout=min(process_timeout, remaining))
                receipt.update(status="COMPLETED", rc=child.returncode)
            except (subprocess.TimeoutExpired, KeyboardInterrupt):
                handlers = {sig: signal.getsignal(sig) for sig in (signal.SIGINT, signal.SIGTERM)}
                for sig in handlers:
                    signal.signal(sig, signal.SIG_IGN)
                try:
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    stdout, stderr = child.communicate()
                finally:
                    for sig, handler in handlers.items():
                        signal.signal(sig, handler)
                receipt.update(status="TIMEOUT_OR_INTERRUPTED", rc=child.returncode)
                raise
    finally:
        receipt["elapsed_seconds"] = time.monotonic() - started
        (directory / "stdout").write_bytes(stdout)
        (directory / "stderr").write_bytes(stderr)
        receipt.update(stdout=descriptor(directory / "stdout"), stderr=descriptor(directory / "stderr"))
        save(directory / "command.json", receipt)
    if receipt["rc"] != 0:
        raise RuntimeError(f"process exited {receipt['rc']}: {argv[0]}")
    return stdout


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("editor", "oracle", "manifest", "output-dir"):
        parser.add_argument("--" + name, required=True, type=Path)
    minimum = len(REPRESENTATIVE)
    parser.add_argument("--cases", type=int, default=minimum,
                        help=f"total cases, minimum {minimum} unless --skip-representative")
    parser.add_argument("--seed", type=int, default=SEED)
    parser.add_argument("--skip-representative", action="store_true",
                        help="emit only seeded cases, for a later chunk of one campaign")
    parser.add_argument("--budget-secs", type=float, default=180, help="total including attestation")
    parser.add_argument("--process-timeout-secs", type=float, default=10)
    parser.add_argument("--editor-arg", action="append", default=[],
                        help="repeat; use --editor-arg=--dump-file=PATH")
    parser.add_argument("--runtime-root", type=Path, help="Neomacs-only NEOMACS_RUNTIME_ROOT")
    args = parser.parse_args()
    floor = 1 if args.skip_representative else minimum
    if not floor <= args.cases <= 100000 or any(
            not math.isfinite(value) or value <= 0
            for value in (args.budget_secs, args.process_timeout_secs)):
        parser.error(f"cases must be {floor}..100000 and deadlines finite positive seconds")

    def interrupted(_signum, _frame):
        raise KeyboardInterrupt("terminated")
    signal.signal(signal.SIGTERM, interrupted)
    root = Path(__file__).resolve().parents[2]
    out = args.output_dir.resolve()
    out.mkdir(parents=True, exist_ok=False)
    deadline = time.monotonic() + args.budget_secs
    result = dict(status="INCOMPLETE_INFRASTRUCTURE", report_only=True, seed=args.seed,
                  skip_representative=args.skip_representative,
                  requested_cases=args.cases, cases=[], limits=[
                      "Public reader syntax, format specs, and print variables only.",
                      "Bounded representative/seeded coverage, not exhaustive read/print compatibility.",
                      "Circular syntax is printed with print-circle so the process returns.",
                      "print-gensym defaults to t so an uninterned symbol is visible."])
    try:
        pins = tomllib.loads((root / "parity-reference.toml").read_text())
        checker = root / "scripts/ci/check-gnu-oracle.sh"
        inputs = {name: descriptor(path) for name, path in dict(
            editor=args.editor, oracle=args.oracle, manifest=args.manifest,
            checker=checker, pins=root / "parity-reference.toml", script=__file__).items()}
        result.update(inputs=inputs, editor_args=args.editor_arg,
                      runtime_root=str(args.runtime_root) if args.runtime_root else None)
        env = dict(os.environ)
        removed_overrides = sorted(key for key in env if key.startswith(("NEOVM_", "NEOMACS_")))
        for key in removed_overrides:
            env.pop(key)
        result["environment_policy"] = {
            "removed_override_names": removed_overrides,
            "policy": "Remove all inherited NEOVM_* and NEOMACS_* overrides; restore only explicit --runtime-root for editor."}
        for key in ("DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "EMACSLOADPATH",
                    "EMACSDATA", "EMACSDOC", "EMACSPATH"):
            env.pop(key, None)
        env.update(LC_ALL="C.UTF-8", TZ="UTC", EMACSNATIVELOADPATH="/dev/null")
        result["environment"] = {key: env.get(key) for key in
                                 ("LC_ALL", "TZ", "EMACSNATIVELOADPATH", "PATH", "LD_LIBRARY_PATH")}
        version_dir = out / "editor-version"
        version_dir.mkdir()
        version_text = command([inputs["editor"]["path"], "--version"], version_dir, env,
                               deadline, args.process_timeout_secs).decode("utf-8", "strict")
        editor_commit, editor_dirty = parse_editor_git_commit(version_text)
        if editor_commit == "unknown":
            raise RuntimeError("editor --version reported Git commit: unknown")
        result["editor_git_commit"] = editor_commit
        result["editor_worktree_dirty"] = editor_dirty
        attestation = out / "attestation"
        attestation.mkdir()
        attested = command(["bash", str(checker), inputs["oracle"]["path"], pins["emacs_version"],
                            inputs["manifest"]["path"], pins["mirror_commit"]], attestation, env,
                           deadline, args.process_timeout_secs)
        result["attestation"] = {"receipt": descriptor(attestation / "command.json"),
                                 "profile_and_features": [line for line in attested.decode().splitlines()
                                                          if line.startswith(("oracle profile:", "oracle features:"))]}
        for index, case in enumerate(cases(args.cases, args.seed, args.skip_representative)):
            directory = out / f"case-{index:04d}"
            directory.mkdir()
            save(directory / "case.json", case)
            script = directory / "form.el"
            script.write_text(form(case))
            row = {"index": index, "class": case["class"], "origin": case["origin"],
                   "case": descriptor(directory / "case.json"), "form": descriptor(script)}
            row["status"] = "INCOMPLETE_PROCESS_OR_PROTOCOL"
            result["cases"].append(row)
            for side in ("oracle", "editor"):
                sandbox = directory / side
                sandbox.mkdir()
                side_env = dict(env, HOME=str(sandbox), TMPDIR=str(sandbox))
                if side == "editor" and args.runtime_root:
                    side_env["NEOMACS_RUNTIME_ROOT"] = str(args.runtime_root.resolve(strict=True))
                argv = [inputs[side]["path"], *(args.editor_arg if side == "editor" else []),
                        "--batch", "--quick", "--load", str(script)]
                raw = command(argv, sandbox, side_env, deadline, args.process_timeout_secs)
                row[side] = {"receipt": descriptor(sandbox / "command.json"), "record": record(raw)}
            row["status"] = ("EQUIVALENT" if row["oracle"]["record"] == row["editor"]["record"]
                             else "SEMANTIC_CANDIDATE")
        for name, before in inputs.items():
            if descriptor(before["path"]) != before:
                raise RuntimeError(f"input changed: {name}")
        result.update(status="COMPLETE_REPORT_ONLY",
                      candidates=sum(row["status"] == "SEMANTIC_CANDIDATE" for row in result["cases"]))
    except (TimeoutError, subprocess.TimeoutExpired) as error:
        result.update(status="INCOMPLETE_TIMEOUT", error=str(error))
    except (OSError, ValueError, RuntimeError, KeyError, KeyboardInterrupt) as error:
        result["error"] = f"{type(error).__name__}: {error}"
    finally:
        result["classes"] = class_counts(result["cases"])
        save(out / "result.json", result)
    print(json.dumps({"status": result["status"], "result": str(out / "result.json"),
                      "candidates": result.get("candidates"), "seed": result["seed"],
                      "classes": result["classes"],
                      "editor_git_commit": result.get("editor_git_commit")}))
    return 0 if result["status"] == "COMPLETE_REPORT_ONLY" else 1


if __name__ == "__main__":
    raise SystemExit(main())
