"""Native nextest reporter regressions; stdlib only, no lanes or workloads.

Run from any checkout:
  python3 -m unittest discover -s scripts/ci/tests -p test_native_contract_inventory.py -v
"""

import hashlib
import importlib.util
import json
from pathlib import Path
import re
import tempfile
import unittest

WORKSPACE = Path(__file__).resolve().parents[3]
FIXTURES = Path(__file__).resolve().parent / "fixtures/native_contract_inventory"


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


parser = load_module(
    "native_contract_inventory", WORKSPACE / "scripts/ci/native_contract_inventory.py"
)
legacy = load_module("legacy_native_inventory", FIXTURES / "old_inventory.py")


class FixtureCase(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.inv = json.loads((FIXTURES / "inventory.json").read_text())
        self.inv["binaries"] = []
        for n, binary in enumerate(self.inv.pop("binary_ids")):
            p = Path(self.temp.name) / str(n)
            p.write_bytes(binary.encode())
            self.inv["binaries"].append(
                {
                    "binary_id": binary,
                    "path": str(p),
                    "sha256": hashlib.sha256(p.read_bytes()).hexdigest(),
                }
            )
        self.text = (FIXTURES / "outer30_with_nested_n1.txt").read_text()

    def verify(self, text):
        summaries = re.findall(
            r"Summary\s+\[[^\]]*\]\s+(\d+)\s+tests run:\s*([^\n\r]*)", text
        )
        return parser.verify(self.inv, text, summaries)

    def outer_lines(self):
        return [
            line for line in self.text.splitlines(True) if re.match(r"^ {8}PASS ", line)
        ]

    def rejected(self, text):
        with self.assertRaises(RuntimeError):
            self.verify(text)


class Outcomes(FixtureCase):
    def test_exact_outer30_with_delimited_nested_n1(self):
        result = self.verify(self.text)
        self.assertEqual(result["normal_selected"], 30)
        self.assertEqual(result["distinct_passed"], 30)
        self.assertTrue(result["all_identities_match"])

    def test_exact_outer30_without_nested_output(self):
        lines = self.text.splitlines(True)
        start = next(i for i, l in enumerate(lines) if l == "  stdout ───\n")
        end = next(
            i for i in range(start, len(lines)) if re.match(r"^ {8}PASS ", lines[i])
        )
        self.assertEqual(
            self.verify("".join(lines[:start] + lines[end:]))["distinct_passed"], 30
        )

    def test_missing_live_and_final_outer_rejected(self):
        first = self.outer_lines()[0]
        self.rejected(self.text.replace(first, "", 1))
        prefix, summary, tail = self.text.partition("     Summary ")
        self.rejected(prefix + summary + tail.replace(first, "", 1))

    def test_duplicate_live_and_final_outer_rejected(self):
        first = self.outer_lines()[0]
        self.rejected(self.text.replace(first, first + first, 1))
        prefix, summary, tail = self.text.partition("     Summary ")
        self.rejected(prefix + summary + tail.replace(first, first + first, 1))

    def test_extra_live_and_final_outer_rejected(self):
        extra = "        PASS [   0.001s] (31/30) unrelated::suite unexpected_case\n"
        self.rejected(self.text.replace("     Summary ", extra + "     Summary ", 1))
        self.rejected(self.text + extra)

    def test_every_nonpass_outer_status_rejected(self):
        first = self.outer_lines()[0]
        for status in ("FAIL", "TIMEOUT", "ABORT", "EXECFAIL", "LEAK", "BOGUS"):
            with self.subTest(status=status):
                self.rejected(
                    self.text.replace(first, first.replace("PASS", status), 1)
                )

    def test_unknown_outer_failure_after_final_output_rejected(self):
        self.rejected(
            self.text + "        BOGUS [   0.001s] (31/30) unrelated::suite broken\n"
        )

    def test_nested_n1_requires_explicit_output_delimiters(self):
        self.rejected(
            self.text.replace("  stdout ───\n", "").replace("  stderr ───\n", "")
        )

    def test_nested_n1_status_unframed_during_live_rejected(self):
        nested = "            PASS [   1.144s] (1/1) nmjit-type-contracts::contracts nmjit_n1_sketch_compile_contracts\n"
        self.rejected(self.text.replace("     Summary ", nested + "     Summary ", 1))

    def test_unframed_nested_summary_rejected(self):
        self.rejected(
            self.text + "         Summary [  1.144s] 1 test run: 1 passed, 0 skipped\n"
        )

    def test_missing_and_duplicate_outer_summary_rejected(self):
        summary = next(
            l for l in self.text.splitlines(True) if l.startswith("     Summary ")
        )
        self.rejected(self.text.replace(summary, ""))
        self.rejected(self.text.replace(summary, summary + summary, 1))

    def test_bad_outer_summary_and_start_counts_rejected(self):
        self.rejected(
            self.text.replace(
                "30 tests run: 30 passed, 0 skipped",
                "30 tests run: 29 passed, 1 failed",
            )
        )
        self.rejected(
            self.text.replace(
                "Starting 30 tests across 8 binaries",
                "Starting 30 tests across 7 binaries",
            )
        )

    def test_wrong_final_identity_order_rejected(self):
        first, second = self.outer_lines()[:2]
        prefix, summary, tail = self.text.partition("     Summary ")
        self.rejected(
            prefix
            + summary
            + tail.replace(
                first, first.split(") ")[0] + ") " + second.split(") ")[1], 1
            )
        )

    def test_output_delimiter_before_final_and_duplicate_stream_rejected(self):
        self.rejected(
            self.text.replace("     Summary ", "  stdout ───\n     Summary ", 1)
        )
        self.rejected(
            self.text.replace("  stdout ───\n", "  stdout ───\n  stdout ───\n", 1)
        )

    def test_malformed_outer_indentation_rejected(self):
        first = self.outer_lines()[0]
        self.rejected(self.text.replace(first, " " + first, 1))
        self.rejected(self.text.replace(first, first[1:], 1))

    def test_binary_hash_check_preserved(self):
        Path(self.inv["binaries"][0]["path"]).write_bytes(b"changed")
        self.rejected(self.text)

    def test_global_summary_argument_cannot_override_outer_summary(self):
        self.assertEqual(
            parser.verify(self.inv, self.text, [("999", "999 passed")])[
                "distinct_passed"
            ],
            30,
        )

    def test_nested_plural_summary_ignored_only_in_delimited_output(self):
        needle = "         Summary [   1.144s] 1 test run: 1 passed, 0 skipped\n"
        spoof = "         Summary [   1.144s] 30 tests run: 0 passed, 30 failed\n"
        self.assertIn(needle, self.text)
        self.assertEqual(
            self.verify(self.text.replace(needle, spoof))["distinct_passed"], 30
        )
        self.rejected(self.text + spoof)

    def test_exact_outer_summary_shape_inside_capture_rejected(self):
        needle = "         Summary [   1.144s] 1 test run: 1 passed, 0 skipped\n"
        self.rejected(
            self.text.replace(
                needle, "     Summary [   1.144s] 30 tests run: 30 passed, 0 skipped\n"
            )
        )

    def test_ignored_and_excluded_cases_rejected(self):
        for key in ("ignored", "excluded"):
            self.inv[key] = [["other::suite", "other_case"]]
            self.rejected(self.text)
            self.inv[key] = []

    def test_wrong_and_duplicate_binary_coverage_rejected(self):
        self.inv["binaries"][0]["binary_id"] = "other::suite"
        self.rejected(self.text)
        self.inv["binaries"][0]["binary_id"] = self.inv["binaries"][1]["binary_id"]
        self.rejected(self.text)

    def test_duplicate_outer_start_inside_captured_section_rejected(self):
        self.rejected(
            self.text.replace(
                "  stderr ───\n",
                "  stderr ───\n    Starting 30 tests across 8 binaries\n",
                1,
            )
        )


class PairedOutcomes(FixtureCase):
    """Each pair isolates one rule against otherwise valid outer30/8 output."""

    def setUp(self):
        super().setUp()
        self.base = (FIXTURES / "outer30.txt").read_text()
        self.first = self.outer_lines()[0]
        self.prefix, self.marker, self.tail = self.base.partition("     Summary ")
        self.n1 = next(
            line
            for line in self.tail.splitlines(True)
            if "nmjit_n1_sketch_compile_contracts" in line
        )
        self.framed_pass = "  stdout ───\n            PASS [   1.144s] (1/1) nmjit-type-contracts::contracts nmjit_n1_sketch_compile_contracts\n"
        self.framed_summary = "  stderr ───\n         Summary [   1.144s] 30 tests run: 0 passed, 30 failed\n"

    def pair(self, text, old_expected, new_expected):
        summaries = re.findall(
            r"Summary\s+\[[^\]]*\]\s+(\d+)\s+tests run:\s*([^\n\r]*)", text
        )
        for label, module, expected in (
            ("old", legacy, old_expected),
            ("new", parser, new_expected),
        ):
            with self.subTest(verifier=label):
                try:
                    value = module.verify(self.inv, text, summaries)
                    actual = "PASS"
                    self.assertEqual(value["distinct_passed"], 30)
                except RuntimeError:
                    actual = "REJECT"
                self.assertEqual(actual, expected)

    def test_pair_valid_outer30(self):
        self.pair(self.base, "PASS", "PASS")

    def test_pair_valid_framed_nested_PASS(self):
        text = (
            self.prefix
            + self.marker
            + self.tail.replace(self.n1, self.n1 + self.framed_pass, 1)
        )
        self.pair(text, "REJECT", "PASS")

    def test_pair_valid_framed_nested_plural_Summary(self):
        text = (
            self.prefix
            + self.marker
            + self.tail.replace(self.n1, self.n1 + self.framed_summary, 1)
        )
        self.pair(text, "REJECT", "PASS")

    def test_pair_outer_FAIL(self):
        self.pair(
            self.base.replace(self.first, self.first.replace("PASS", "FAIL"), 1),
            "PASS",
            "REJECT",
        )

    def test_pair_duplicate_outer_live(self):
        self.pair(
            self.base.replace(self.first, self.first + self.first, 1), "PASS", "REJECT"
        )

    def test_pair_missing_outer_live(self):
        self.pair(self.base.replace(self.first, "", 1), "PASS", "REJECT")

    def test_pair_malformed_outer_status(self):
        text = self.base.replace(
            self.first, self.first.replace("( 1/30)", "(broken/30)"), 1
        )
        self.assertNotEqual(text, self.base)
        self.pair(text, "PASS", "REJECT")

    def test_pair_unknown_outer_status(self):
        self.pair(
            self.base.replace(self.first, self.first.replace("PASS", "MYSTERY"), 1),
            "PASS",
            "REJECT",
        )

    def test_pair_duplicate_outer_final(self):
        self.pair(
            self.prefix
            + self.marker
            + self.tail.replace(self.first, self.first + self.first, 1),
            "PASS",
            "REJECT",
        )

    def test_pair_missing_outer_final(self):
        self.pair(
            self.prefix + self.marker + self.tail.replace(self.first, "", 1),
            "PASS",
            "REJECT",
        )

    def test_pair_extra_outer_identity(self):
        self.pair(
            self.base
            + "        PASS [  0.001s] (31/30) unrelated::suite unexpected_case\n",
            "REJECT",
            "REJECT",
        )

    def test_pair_unframed_nested_PASS(self):
        self.pair(self.base + self.framed_pass.split("\n", 1)[1], "REJECT", "REJECT")

    def test_pair_unframed_nested_plural_Summary(self):
        self.pair(self.base + self.framed_summary.split("\n", 1)[1], "REJECT", "REJECT")


if __name__ == "__main__":
    unittest.main(verbosity=2)
