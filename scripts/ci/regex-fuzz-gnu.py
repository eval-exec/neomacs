#!/usr/bin/env python3
"""Bounded, attested GNU regexp comparison; semantic candidates are report-only.

This complements the three internal differential fuzz targets. It does not
consume their arbitrary internal bytes: all cases here are public Elisp strings
and character positions. No snapshots are read or refreshed. Python >=3.11.

Required arguments: --editor, --oracle, --manifest, --output-dir. The output
directory must not already exist. The report records editor_git_commit from
the editor binary's `--version` output (`Git commit:`), not from the source
tree HEAD.

Example:
  python3 scripts/ci/regex-fuzz-gnu.py \\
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

SEED = 0xA36031
BEGIN = b"REGEX_GNU_RESULT_BEGIN\n"
END = b"\nREGEX_GNU_RESULT_END\n"


def descriptor(path):
    path = Path(path).resolve(strict=True)
    return {"path": str(path), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "bytes": path.stat().st_size}


def save(path, value):
    path.write_text(json.dumps(value, ensure_ascii=True, indent=2) + "\n")


def cases(count):
    # Every fixed pattern is exercised in all three operations before random
    # additions. Literal NUL and high unibyte values are valid public strings.
    fixed = [
        ("a", "ba", False, False), ("A", "aA", True, False),
        (r"\(a\)?\(b\)", "b ab", False, False),
        (r"\`a\|b\'", "a\nb", False, False),
        ("^b$", "a\nb\nc", False, False),
        (r"\<word\>", "x word!", False, False),
        ("あ+", "éああz", False, False), ("É", "éÉ", True, False),
        ("[éあ]", "zあé", False, False),
        ("\x00+", "a\x00\x00b", False, False),
        ("[\x80-\xff]", "a\x80\xffb", False, True),
        (r"\(a\)\1", "zaab", False, True),
        ("a*?", "aa", False, False), ("", "あx", False, False),
        ("[", "abc", False, False), (r"\(", "abc", False, False),
    ]
    result = []
    for pattern, text, fold, unibyte in fixed:
        for operation in ("string", "forward", "backward"):
            result.append(dict(pattern=pattern, text=text, case_fold=fold,
                               unibyte=unibyte, operation=operation,
                               start=len(text) if operation == "backward" else 0,
                               noerror=False, origin="representative"))
    if count < len(result):
        raise ValueError(f"--cases must be >= {len(result)} (full representative set)")
    rng = random.Random(SEED)
    # No nested nullable repeats or malformed internal text: expensive cases
    # belong in separately bounded triage, not an accidental weekly hang.
    atoms = ["a", "b", ".", "[ab]", r"\(a\|b\)", "é", "あ"]
    for _ in range(count - len(result)):
        unibyte = bool(rng.getrandbits(1))
        alphabet = "abAB\n\x00\x80\xff" if unibyte else "abAB\néあ"
        text = "".join(rng.choice(alphabet) for _ in range(rng.randrange(25)))
        atom = rng.choice(atoms[:5] if unibyte else atoms)
        pattern = rng.choice([atom, atom + "?", atom + "+", "^" + atom,
                              atom + "$", r"\(" + atom + r"\)b?"])
        operation = rng.choice(["string", "forward", "backward"])
        result.append(dict(pattern=pattern, text=text, case_fold=bool(rng.getrandbits(1)),
                           unibyte=unibyte, operation=operation,
                           start=rng.randrange(len(text) + 1), noerror=bool(rng.getrandbits(1)),
                           origin="seeded"))
    return result


def lisp_string(text, unibyte):
    constructor = "unibyte-string" if unibyte else "string"
    return "(" + constructor + "".join(f" {ord(c)}" for c in text) + ")"


def form(case):
    pattern = lisp_string(case["pattern"], case["unibyte"])
    text = lisp_string(case["text"], case["unibyte"])
    operation = case["operation"]
    call = (f"(string-match pattern text {case['start']})" if operation == "string"
            else f"(re-search-{operation} pattern nil {'t' if case['noerror'] else 'nil'})")
    # match-data t appends the buffer itself. Normalize only that identity,
    # while retaining the full integer/nil list and every error datum. String
    # contents become code lists so printer escaping is not the comparison.
    return f""";; -*- lexical-binding: t; -*-
(defun regex-gnu-normalize (value)
  (cond ((stringp value) (list 'string (string-to-list value) (multibyte-string-p value)))
        ((bufferp value) 'buffer)
        ((consp value) (cons (regex-gnu-normalize (car value))
                            (regex-gnu-normalize (cdr value))))
        (t value)))
(let ((text {text}) (pattern {pattern})
      (print-length nil) (print-level nil) (coding-system-for-write 'utf-8-unix))
  (with-temp-buffer
    (set-buffer-multibyte {'nil' if case['unibyte'] else 't'})
    (setq-local case-fold-search {'t' if case['case_fold'] else 'nil'})
    (insert text)
    (goto-char {case['start'] + 1})
    (set-match-data nil)
    (let ((outcome
           (condition-case err
               (let* ((answer {call}) (data (match-data t)) (captures nil))
                 (when answer
                   (dotimes (i (/ (length data) 2))
                     (push ({'match-string-no-properties i text' if operation == 'string' else 'match-string-no-properties i'}) captures)))
                 (list 'ok answer (point) data (nreverse captures)))
             (error (list 'error err (point) (match-data t))))))
      (princ "REGEX_GNU_RESULT_BEGIN\\n")
      (prin1 (regex-gnu-normalize outcome))
      (princ "\\nREGEX_GNU_RESULT_END\\n"))))
"""


def parse_editor_git_commit(version_text):
    """Return `(commit, dirty)` from a Neomacs `--version` listing.

    `commit` is `unknown` or a 40- or 64-digit hexadecimal object id. A dirty
    worktree keeps that id and sets `dirty`.
    """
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
                # The checker launches multiple oracle processes. Terminate
                # its entire owned session, then reap before returning. A
                # second interruption must not skip the owned-child reap.
                handlers = {sig: signal.getsignal(sig) for sig in (signal.SIGINT, signal.SIGTERM)}
                for sig in handlers:
                    signal.signal(sig, signal.SIG_IGN)
                try:
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass  # Leader already exited; still drain/reap below.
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
    parser.add_argument("--cases", type=int, default=128, help="total cases, minimum 48; fixed set first")
    parser.add_argument("--budget-secs", type=float, default=120, help="total including attestation")
    parser.add_argument("--process-timeout-secs", type=float, default=10)
    parser.add_argument("--editor-arg", action="append", default=[], help="repeat; use --editor-arg=--dump-file=PATH")
    parser.add_argument("--runtime-root", type=Path, help="Neomacs-only NEOMACS_RUNTIME_ROOT")
    args = parser.parse_args()
    if not 48 <= args.cases <= 10000 or any(not math.isfinite(x) or x <= 0 for x in
                                           (args.budget_secs, args.process_timeout_secs)):
        parser.error("cases must be 48..10000 and deadlines finite positive seconds")
    def interrupted(_signum, _frame):
        raise KeyboardInterrupt("terminated")
    signal.signal(signal.SIGTERM, interrupted)
    root = Path(__file__).resolve().parents[2]
    out = args.output_dir.resolve()
    out.mkdir(parents=True, exist_ok=False)
    deadline = time.monotonic() + args.budget_secs
    result = dict(status="INCOMPLETE_INFRASTRUCTURE", report_only=True, seed=SEED,
                  requested_cases=args.cases, cases=[], limits=[
                      "Public representable Elisp strings only; internal malformed byte artifacts need separate triage.",
                      "Bounded representative/seeded coverage, not exhaustive regexp compatibility."])
    try:
        pins = tomllib.loads((root / "parity-reference.toml").read_text())
        checker = root / "scripts/ci/check-gnu-oracle.sh"
        inputs = {name: descriptor(path) for name, path in dict(
            editor=args.editor, oracle=args.oracle, manifest=args.manifest,
            checker=checker, pins=root / "parity-reference.toml", script=__file__).items()}
        result.update(inputs=inputs, editor_args=args.editor_arg, runtime_root=str(args.runtime_root) if args.runtime_root else None)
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
            row["status"] = "EQUIVALENT" if row["oracle"]["record"] == row["editor"]["record"] else "SEMANTIC_CANDIDATE"
        for name, before in inputs.items():
            if descriptor(before["path"]) != before:
                raise RuntimeError(f"input changed: {name}")
        result.update(status="COMPLETE_REPORT_ONLY", candidates=sum(row["status"] == "SEMANTIC_CANDIDATE" for row in result["cases"]))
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
