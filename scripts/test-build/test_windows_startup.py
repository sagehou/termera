# SPDX-License-Identifier: GPL-3.0-only

import sys
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "windows"))
from startup import ROUNDS, SAMPLES, compare_samples, digest, unpack


class StartupTests(unittest.TestCase):
    def test_reject_unverified_package_before_extraction(self):
        with tempfile.TemporaryDirectory() as name:
            path = Path(name) / "fixture.zip"
            target = path.parent / "unpacked"
            with ZipFile(path, "w") as archive:
                archive.writestr("motty.exe", b"fixture")
                archive.writestr("motty-data/README.txt", b"fixture")
            with self.assertRaises(ValueError):
                unpack(path, "0" * 64, target, "motty")
            self.assertFalse(target.exists())
            self.assertEqual(unpack(path, digest(path), target, "motty"), target / "motty.exe")

    def test_one_observation_per_process_and_incomplete_counters_stay_missing(self):
        with tempfile.TemporaryDirectory() as name:
            context = dict(scenario="startup", fixture="empty", machine="VM",
                           software="Windows", configuration="defaults")
            def runs(value):
                mem = dict(n=SAMPLES, median=value)
                return [dict(metrics=dict(private_bytes=mem, working_set_bytes=mem,
                                          cpu_cores=dict(n=4, median=0.1),
                                          gpu_committed_bytes=None)) for _ in range(ROUNDS)]
            args = Path(name), context, {"motty": runs(200), "termera": runs(100)}, {
                "motty": "reference", "termera": "candidate"}
            comparison = compare_samples(*args)
            self.assertEqual(comparison["private_bytes"]["median_improvement_factor"], 2)
            self.assertEqual(comparison["working_set_bytes"]["candidate"]["n"], ROUNDS)
            self.assertIsNone(comparison["gpu_committed_bytes"])
            self.assertIsNone(comparison["cpu_cores"])
            args[2]["motty"].pop()
            with self.assertRaises(ValueError):
                compare_samples(*args)
