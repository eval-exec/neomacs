"""Protocol/generation checks; these do not establish read/print compatibility."""

import importlib.util
from pathlib import Path
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "read-print-fuzz-gnu.py"
SPEC = importlib.util.spec_from_file_location("read_print_fuzz_gnu", SCRIPT)
report = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(report)


class ReadPrintGnuReportTests(unittest.TestCase):
    def test_full_representative_prefix_is_preserved(self):
        minimum = len(report.FIXED)
        fixed = report.cases(minimum)
        generated = report.cases(minimum + 16)
        self.assertEqual(generated[:minimum], fixed)
        self.assertEqual(generated, report.cases(minimum + 16))
        syntaxes = {case["syntax"] for case in fixed}
        self.assertIn("?\\C-\\M-x", syntaxes)
        self.assertIn("#s(hash-table size 2 test eq data (a 1))", syntaxes)
        self.assertTrue(any(case["syntax"].startswith("#&") for case in fixed))
        self.assertTrue(any("あ" in case["syntax"] for case in fixed))
        self.assertTrue(any(case["format"] in ("%d", "%x", "%e", "%g") for case in fixed))
        with self.assertRaises(ValueError):
            report.cases(minimum - 1)

    def test_data_is_encoded_as_codepoints_not_lisp_source(self):
        hostile = '"\\)\n\x00あ'
        self.assertEqual(report.lisp_string(hostile), "(string 34 92 41 10 0 12354)")

    def test_record_rejects_partial_duplicate_and_unframed_output(self):
        valid = report.BEGIN + b'(ok "1" "1")' + report.END
        self.assertEqual(report.record(valid), '(ok "1" "1")')
        for invalid in (b"", valid + valid, b"unexpected\n" + valid,
                        valid + b"unexpected", report.BEGIN + b"(ok)\n(extra)" + report.END,
                        report.BEGIN + b"\xff" + report.END):
            with self.assertRaises(ValueError):
                report.record(invalid)

    def test_editor_git_commit_accepts_the_version_line(self):
        clean = "Neomacs 0.0.0\nGit commit: " + ("ab" * 20) + "\nSource date: x\n"
        self.assertEqual(report.parse_editor_git_commit(clean), ("ab" * 20, False))
        dirty = "Git commit: " + ("cd" * 32) + " (dirty)\n"
        self.assertEqual(report.parse_editor_git_commit(dirty), ("cd" * 32, True))
        self.assertEqual(report.parse_editor_git_commit("Git commit: unknown\n"), ("unknown", False))
        for invalid in ("no commit line\n", "Git commit: short\n", "Git commit: " + ("zz" * 20) + "\n"):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                report.parse_editor_git_commit(invalid)

    def test_record_requires_a_generated_outcome(self):
        error = b"(error (invalid-read-syntax))"
        self.assertEqual(report.record(report.BEGIN + error + report.END), error.decode())
        for invalid in (b"garbage", b"(other nil)", b'(ok "1" "1"'):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                report.record(report.BEGIN + invalid + report.END)


if __name__ == "__main__":
    unittest.main()
