# SPDX-License-Identifier: GPL-3.0-only
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from compare_runs import compare, load_run


def run(**overrides):
    return dict({
        "revision": "example", "scenario": "terminal-input", "fixture": "sha256:test",
        "machine": "test laptop", "software": "OS/browser versions", "configuration": "fixed",
        "metric": "latency", "unit": "ms", "direction": "lower",
        "samples": [1, 2, 3, 4, 5],
    }, **overrides)


class CompareTest(unittest.TestCase):
    def test_direction_and_spread(self):
        before, after = run(), run(samples=[4, 6, 8, 2, 10])
        result = compare(before, after)
        self.assertEqual(result["median_improvement_factor"], 0.5)
        self.assertEqual(result["baseline"]["p95"], 5)
        self.assertTrue(result["observed_ranges_overlap"])
        before["direction"] = after["direction"] = "higher"
        self.assertEqual(compare(before, after)["median_improvement_factor"], 2)

    def test_refuses_different_context_or_repeat_count(self):
        with self.assertRaisesRegex(ValueError, "fixture"):
            compare(run(), run(fixture="different"))
        with self.assertRaisesRegex(ValueError, "number of repeats"):
            compare(run(), run(samples=[1] * 6))

    def test_even_repeat_median_avoids_intermediate_overflow(self):
        large = run(samples=[1.7e308] * 6)
        self.assertEqual(compare(large, large)["baseline"]["median"], 1.7e308)

    def test_zero_is_not_a_speedup(self):
        r = compare(run(), run(samples=[0] * 5))
        self.assertIsNone(r["median_improvement_factor"])
        self.assertFalse(r["observed_ranges_overlap"])

    def test_load_checks_invalid_data_and_sample_count(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "run.json"
            for samples in ([1] * 4, [1, 2, 3, 4, True], [1, 2, 3, 4, float("nan")],
                            [-1, 1, 2, 3, 4]):
                path.write_text(json.dumps(run(samples=samples)), encoding="utf-8")
                with self.assertRaises(ValueError):
                    load_run(path)
            path.write_text(json.dumps(run()), encoding="utf-8")
            self.assertEqual(load_run(path), run())
