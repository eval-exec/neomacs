#!/usr/bin/env python3
"""Bounded, attested GNU read/print/format comparison; candidates are report-only.

Cases are public Elisp reader syntax and a format spec. Both editors evaluate
the same form: `(read INPUT)`, `(prin1-to-string` of that object), and
`(format SPEC object)`. No snapshots are read or refreshed. Python >=3.11.

A bad oracle, a dead process, a missing marker, or a malformed record leaves
the report `INCOMPLETE_*` and a non-zero exit. Semantic differences are
`SEMANTIC_CANDIDATE` inside a `COMPLETE_REPORT_ONLY` report.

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
    --budget-secs 120 --cases 128 --process-timeout-secs 10
"""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import random
import signal
import subprocess
import time
import tomllib

SEED = 0x523431
BEGIN = b"READ_PRINT_RESULT_BEGIN\n"
END = b"\nREAD_PRINT_RESULT_END\n"
SPECS = ("%s", "%S", "%d", "%x", "%e", "%g", "%5d", "%.2f", "%+08.2g")
FIXED = (
    ("0", "%d"), ("-1", "%d"), ("+42", "%5d"),
    ("#b1010", "%d"), ("#o755", "%o"), ("#x2a", "%x"), ("#24r10", "%d"),
    ("1.", "%s"), ("1.0", "%g"), (".5", "%e"), ("-.5", "%+e"),
    ("1e2", "%g"), ("1.5e-3", "%.4e"),
    ("1.0e+INF", "%g"), ("-0.0", "%g"), ("1.0e+NaN", "%g"),
    ("?a", "%s"), ("?\\n", "%S"), ("?\\C-a", "%S"), ("?\\M-a", "%S"),
    ("?\\C-\\M-x", "%S"), ("?あ", "%S"),
    ('"abc"', "%s"), ('"a\\nb"', "%S"), ('"\\"\\\\"', "%S"), ('"éあ"', "%s"),
    ("foo", "%s"), ("\\(bar\\)", "%S"), ("a\\ b", "%S"), ("t", "%s"), ("nil", "%S"),
    ("()", "%s"), ("(a . b)", "%S"), ("(a b c)", "%s"),
    ("[1 2]", "%S"), ("#(a b)", "%S"),
    ('#&8"\\x0f"', "%S"),
    ("#s(hash-table size 2 test eq data (a 1))", "%S"),
    ("'foo", "%S"), ("#'car", "%s"),
)


def descriptor(path):
    path = Path(path).resolve(strict=True)
    return {"path": str(path), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "bytes": path.stat().st_size}


def save(path, value):
    path.write_text(json.dumps(value, ensure_ascii=True, indent=2) + "\n")


def cases(count):
    result = [dict(syntax=syntax, format=spec, origin="representative")
              for syntax, spec in FIXED]
    if count < len(result):
        raise ValueError(f"--cases must be >= {len(result)} (full representative set)")
    rng = random.Random(SEED)
    atoms = ["a", "b", "foo", "é", "あ"]
    for _ in range(count - len(result)):
        kind = rng.choice(("integer", "float", "string", "symbol", "list", "char"))
        if kind == "integer":
            radix = rng.choice(("#b", "#o", "#x", ""))
            digits = format(rng.randrange(0, 64), {"#b": "b", "#o": "o", "#x": "x", "": "d"}[radix])
            sign = "-" if rng.getrandbits(1) else ""
            syntax = f"{radix}{sign}{digits}" if radix else f"{sign}{digits}"
        elif kind == "float":
            syntax = rng.choice((
                f"{rng.uniform(-9, 9):.3f}",
                f"{rng.uniform(-9, 9):.1e}",
                rng.choice(("1.0e+INF", "-0.0", "1.0e+NaN", ".5")),
            ))
        elif kind == "string":
            body = "".join(rng.choice("ab\n\\\"éあ") for _ in range(rng.randrange(4)))
            syntax = '"' + body.replace("\\", "\\\\").replace('"', '\\"') + '"'
        elif kind == "symbol":
            syntax = "\\" + rng.choice(atoms) if rng.getrandbits(1) else rng.choice(("foo", "t", "nil", "a\\ b"))
        elif kind == "list":
            syntax = "(" + " ".join(rng.choice(("a", "b", "1")) for _ in range(rng.randrange(3))) + ")"
        else:
            syntax = rng.choice(("?a", "?\\n", "?\\C-a", "?\\C-\\M-x", "?あ"))
        result.append(dict(syntax=syntax, format=rng.choice(SPECS), origin="seeded"))
    return result


def lisp_string(text):
    return "(string" + "".join(f" {ord(c)}" for c in text) + ")"


def form(case):
    source = lisp_string(case["syntax"])
    spec = lisp_string(case["format"])
    # Print controls are set only when bound, so a missing variable does not
    # abort the process before the result marker. The outer prin1 is the record.
    return f""";; -*- lexical-binding: t; -*-
(let ((print-length nil) (print-level nil) (print-circle nil)
      (print-escape-newlines t)
      (coding-system-for-write 'utf-8-unix)
      (input {source}) (spec {spec}))
  (when (boundp 'print-escape-control-characters)
    (setq print-escape-control-characters t))
  (let ((outcome
         (condition-case err
             (let* ((object (read input))
                    (printed (prin1-to-string object))
                    (formatted
                     (condition-case ferr
                         (format spec object)
                       (error (list 'format-error ferr)))))
               (list 'ok printed formatted))
           (error (list 'error err)))))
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
    minimum = len(FIXED)
    parser.add_argument("--cases", type=int, default=128,
                        help=f"total cases, minimum {minimum}; fixed set first")
    parser.add_argument("--budget-secs", type=float, default=180, help="total including attestation")
    parser.add_argument("--process-timeout-secs", type=float, default=10)
    parser.add_argument("--editor-arg", action="append", default=[],
                        help="repeat; use --editor-arg=--dump-file=PATH")
    parser.add_argument("--runtime-root", type=Path, help="Neomacs-only NEOMACS_RUNTIME_ROOT")
    args = parser.parse_args()
    if not minimum <= args.cases <= 10000 or any(
            not math.isfinite(value) or value <= 0
            for value in (args.budget_secs, args.process_timeout_secs)):
        parser.error(f"cases must be {minimum}..10000 and deadlines finite positive seconds")

    def interrupted(_signum, _frame):
        raise KeyboardInterrupt("terminated")
    signal.signal(signal.SIGTERM, interrupted)
    root = Path(__file__).resolve().parents[2]
    out = args.output_dir.resolve()
    out.mkdir(parents=True, exist_ok=False)
    deadline = time.monotonic() + args.budget_secs
    result = dict(status="INCOMPLETE_INFRASTRUCTURE", report_only=True, seed=SEED,
                  requested_cases=args.cases, cases=[], limits=[
                      "Public reader syntax and format specs only.",
                      "Bounded representative/seeded coverage, not exhaustive read/print compatibility."])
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
        for index, case in enumerate(cases(args.cases)):
            directory = out / f"case-{index:04d}"
            directory.mkdir()
            save(directory / "case.json", case)
            script = directory / "form.el"
            script.write_text(form(case))
            row = {"index": index, "case": descriptor(directory / "case.json"), "form": descriptor(script)}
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
        save(out / "result.json", result)
    print(json.dumps({"status": result["status"], "result": str(out / "result.json"),
                      "candidates": result.get("candidates"),
                      "editor_git_commit": result.get("editor_git_commit")}))
    return 0 if result["status"] == "COMPLETE_REPORT_ONLY" else 1


if __name__ == "__main__":
    raise SystemExit(main())
