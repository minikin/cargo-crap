"""Tests for bench.py. Run: python3 -B scripts/bench/test.py"""

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench


def pull(merge, head="h", base="recorded"):
    return {"merge_commit_sha": merge, "head": {"sha": head}, "base": {"sha": base}}


def run(number, decision, always, planned):
    side = {"always": {"seconds": always}, "planned": {"seconds": planned, "plan": 1}}
    return {"number": number, "decision": decision, "cold": side, "cached": side}


class BenchTest(unittest.TestCase):
    def test_the_base_is_what_the_pull_request_was_merged_onto(self):
        self.assertEqual(bench.base_of(pull("m"), "parent"), "parent")
        self.assertEqual(bench.base_of(pull("h"), "parent"), "recorded")
        self.assertEqual(bench.base_of(pull("m"), None), "recorded")

    def test_a_renamed_default_branch_keeps_its_older_pull_requests(self):
        self.assertTrue(bench.into_default("master", "main"))
        self.assertTrue(bench.into_default("trunk", "trunk"))
        self.assertFalse(bench.into_default("v3-maintenance", "main"))

    def test_failed_tests_are_summed_over_every_target(self):
        output = (
            "test result: FAILED. 3 passed; 2 failed; 0 ignored; 0 measured\n"
            "noise\ntest result: ok. 9 passed; 0 failed; 1 ignored; 0 measured\n"
            "test result: FAILED. 0 passed; 11 failed; 0 ignored; 0 measured\n"
        )
        self.assertEqual(bench.failed_tests(output), 13)

    def test_the_saving_compares_the_measured_totals(self):
        with tempfile.TemporaryDirectory() as directory:
            results = Path(directory)
            decisions = [("pass", "pass"), ("pass", "needs-coverage"), ("fail", "fail"), ("error", "error")]
            bench.save(results / "fd/replay.json", {"pulls": [
                {"decision": {"30": a, "15": b}} for a, b in decisions]})
            bench.save(results / "fd/time.json", {"runs": [
                run(1, "pass", 100, 40), run(2, "fail", 60, 60)]})
            row = bench.summary("fd", results)
            self.assertEqual((row[30], row[15]), ((2, 3), (1, 3)))
            self.assertAlmostEqual(row["cached"]["one-step"]["saved"], 1 - 100 / 160)
            self.assertAlmostEqual(row["cached"]["own-step"]["saved"], 1 - 61 / 160)
            self.assertIn("| fd | 67% | 80 s | 1.0 s | 38% |", bench.tables(results)["summary"])

    def test_the_timed_pull_requests_are_spread_over_the_list(self):
        self.assertEqual(bench.spaced(list(range(7)), 3), [0, 2, 4, 6, 1, 3, 5])
        self.assertEqual(bench.spaced([1, 2], 10), [1, 2])

    def test_blocks_replace_only_what_is_between_their_markers(self):
        text = "a\n<!-- bench:x -->\nold\n<!-- /bench:x -->\nb\n"
        filled = bench.fill(text, {"x": ["new"], "absent": ["no"]})
        self.assertEqual(filled, "a\n<!-- bench:x -->\n\nnew\n\n<!-- /bench:x -->\nb\n")
        self.assertEqual(bench.fill(filled, {"x": ["new"]}), filled)

    def test_the_workflow_measures_every_project(self):
        workflow = (bench.ROOT / ".github/workflows/bench.yml").read_text()
        listed = workflow.split("default: '[", 1)[1].split("]", 1)[0]
        self.assertEqual(json.loads(f"[{listed}]"), list(bench.PROJECTS))

    def test_a_failure_is_reported_from_its_first_error(self):
        output = "Compiling a\nerror[E1]: cause\n --> a.rs\nwarning: build failed\n"
        self.assertTrue(bench.errors(output).startswith("error[E1]: cause"))
        self.assertEqual(bench.errors("one\ntwo"), "one\ntwo")


if __name__ == "__main__":
    unittest.main()
