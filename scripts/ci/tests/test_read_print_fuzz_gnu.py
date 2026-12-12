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
        minimum = len(report.REPRESENTATIVE)
        self.assertGreaterEqual(minimum, 80)
        fixed = report.cases(minimum)
        generated = report.cases(minimum + 16)
        self.assertEqual(generated[:minimum], fixed)
        self.assertEqual(generated, report.cases(minimum + 16))
        syntaxes = {case["syntax"] for case in fixed}
        for required in (
                r"?\C-\M-\S-x", r"?\^?", r"?\d", r"?\N{LATIN SMALL LETTER A}",
                r"?\u00e9", r"?\Mx", "##", r"\1", "#:x", "#_foo",
                r'"\N{LATIN SMALL LETTER A}"', r'"\u00e9"', r'"\x41\ "',
                r'"\377"', r'"\000"', "#1=(a . #1#)", "-0.0", "1.0e+INF",
                "-0.0e+NaN", "42e+NaN", "1.", "1.0", "1e5", "1.e5",
                "2305843009213693952", "#x4000000000000000",
                '#("abc" 0 1 (face bold))', report.CHAR_TABLE, report.DEEP):
            self.assertIn(required, syntaxes)
        self.assertTrue(any(case["syntax"].startswith("#&") for case in fixed))
        self.assertTrue(any(case["format"] in ("%1$s", "%#x", "%+08.2g", "%q")
                            for case in fixed))
        self.assertEqual(set(report.CLASSES), {case["class"] for case in fixed})
        with self.assertRaises(ValueError):
            report.cases(minimum - 1)

    def test_seeded_stream_is_stable_and_weighted_classes_appear(self):
        seeded = report.cases(64, seed=7, skip_representative=True)
        self.assertEqual(seeded, report.cases(64, seed=7, skip_representative=True))
        self.assertNotEqual(seeded, report.cases(64, seed=8, skip_representative=True))
        self.assertTrue(all(case["origin"] == "seeded" and case["seed"] == 7
                            for case in seeded))
        self.assertGreater(len({case["class"] for case in seeded}), 1)
        for case in seeded:
            if report.CIRCLE.search(case["syntax"]):
                self.assertTrue(case["print"]["print-circle"])

    def test_data_is_encoded_as_codepoints_not_lisp_source(self):
        hostile = '"\\)\n\x00あ'
        self.assertEqual(report.lisp_string(hostile), "(string 34 92 41 10 0 12354)")
        case = report.make_case("string", hostile, "%s", "representative",
                                overrides={"print-escape-newlines": False})
        text = report.form(case)
        self.assertIn("(string 34 92 41 10 0 12354)", text)
        self.assertIn("(print-escape-newlines nil)", text)
        self.assertIn('READ_PRINT_RESULT_BEGIN', text)
        self.assertNotIn(hostile, text)

    def test_input_binding_is_visible_to_read(self):
        text = report.form(report.REPRESENTATIVE[0])
        self.assertIn("(let* ((coding-system-for-write", text)
        self.assertLess(text.index("(input "), text.index("(read input)"))
        self.assertLess(text.index("(spec "), text.index("(format spec "))

    def test_circular_and_shorthand_forms_are_closed(self):
        circular = next(case for case in report.REPRESENTATIVE
                        if case["syntax"] == "#1=(a . #1#)")
        self.assertTrue(circular["print"]["print-circle"])
        self.assertIn("(print-circle t)", report.form(circular))
        shorthand = next(case for case in report.REPRESENTATIVE if case["shorthand"])
        self.assertIn("(read-symbol-shorthands '((\"s-\" . \"neomacs-fuzz-\")))",
                      report.form(shorthand))
        plain = next(case for case in report.REPRESENTATIVE
                     if case["syntax"] == "foo")
        self.assertIn("(read-symbol-shorthands nil)", report.form(plain))

    def test_class_counts_partition_rows(self):
        rows = [{"class": "number", "status": "EQUIVALENT"},
                {"class": "number", "status": "SEMANTIC_CANDIDATE"},
                {"class": "format", "status": "INCOMPLETE_PROCESS_OR_PROTOCOL"}]
        counts = report.class_counts(rows)
        self.assertEqual(counts["number"], {"equivalent": 1, "candidates": 1, "other": 0})
        self.assertEqual(counts["format"]["other"], 1)
        self.assertEqual(counts["string"], {"equivalent": 0, "candidates": 0, "other": 0})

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
