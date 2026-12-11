"""Protocol/generation checks; these do not establish regexp compatibility."""

import importlib.util
from pathlib import Path
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "regex-fuzz-gnu.py"
SPEC = importlib.util.spec_from_file_location("regex_fuzz_gnu", SCRIPT)
report = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(report)


class RegexGnuReportTests(unittest.TestCase):
    def test_full_representative_prefix_is_preserved(self):
        fixed = report.cases(48)
        generated = report.cases(128)
        self.assertEqual(generated[:48], fixed)
        self.assertEqual(generated, report.cases(128))
        self.assertEqual({case["operation"] for case in fixed}, {"string", "forward", "backward"})
        self.assertTrue(any(case["unibyte"] and "\xff" in case["text"] for case in fixed))
        self.assertTrue(any("あ" in case["text"] for case in fixed))
        self.assertTrue(any(case["case_fold"] for case in fixed))
        with self.assertRaises(ValueError):
            report.cases(47)

    def test_data_is_encoded_as_codepoints_not_lisp_source(self):
        hostile = '"\\)\n\x00あ'
        self.assertEqual(report.lisp_string(hostile, False), "(string 34 92 41 10 0 12354)")
        self.assertEqual(report.lisp_string("\xff", True), "(unibyte-string 255)")

    def test_record_rejects_partial_duplicate_and_unframed_output(self):
        valid = report.BEGIN + b"(ok nil 1 nil nil)" + report.END
        self.assertEqual(report.record(valid), "(ok nil 1 nil nil)")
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
        error = b"(error (invalid-regexp) 1 nil)"
        self.assertEqual(report.record(report.BEGIN + error + report.END), error.decode())
        for invalid in (b"garbage", b"(other nil)", b"(ok nil 1 nil nil"):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                report.record(report.BEGIN + invalid + report.END)


if __name__ == "__main__":
    unittest.main()
