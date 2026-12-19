# SPDX-License-Identifier: GPL-3.0-only

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "windows"))
from evidence import comparison, summarize


class EvidenceTests(unittest.TestCase):
    def report(self, last):
        with tempfile.TemporaryDirectory() as directory:
            sample = Path(directory) / "sample.csv"
            sample.write_text(
                'elapsed_s,processes,processes_read,private_bytes,working_set_bytes,cpu_cores,gpu_committed_bytes\n'
                '0.1,2,2,512,256,,\n' + last + '\n', encoding="utf-8-sig")
            return summarize(sample, 2)

    def test_unavailable_gpu_is_not_zero_or_added_to_process_memory(self):
        report = self.report('1.2,2,2,1024,512,0.25,')
        self.assertEqual(report["private_bytes"]["median"], 768)
        self.assertEqual(report["cpu_cores"]["n"], 1)
        self.assertIsNone(report["gpu_committed_bytes"])
        measured = self.report('1.2,2,2,1024,512,,0')
        self.assertEqual(measured["gpu_committed_bytes"]["median"], 0)
        self.assertIsNone(measured["cpu_cores"])

    def test_rejects_missing_workers_invalid_values_and_backwards_time(self):
        for row in ('1.2,2,1,1,1,0,', '1.2,1,1,1,1,nan,', '0.05,2,2,1,1,0,', '1,1,1,1,,0,'):
            with self.assertRaises(ValueError):
                self.report(row)

    def test_review_links_both_scales_locales_and_the_approved_reference(self):
        html = comparison("sample-revision")
        self.assertIn("sample-revision", html)
        self.assertEqual(html.count("<section>"), 16)
        self.assertIn("workspace-desktop.png", html)
        self.assertIn("150/07-ssh-conflict-zh.png", html)
        self.assertIn("100/08-settings-terminal-en.png", html)
        self.assertIn("100/09-transfer-review-zh.png", html)
        self.assertIn("150/10-settings-transfers-en.png", html)
        self.assertIn("150/11-monitor-zh.png", html)
