# SPDX-License-Identifier: GPL-3.0-only

import tempfile
import unittest
from pathlib import Path

from sample_linux import read_sample


class SampleTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        root = Path(scratch.name)
        self.scope = root / "scope"
        self.proc = root / "proc"
        self.write(self.scope / "cgroup.procs", "101\n")
        self.write(self.scope / "cpu.stat", "usage_usec 123\nuser_usec 98\n")
        self.write(self.scope / "memory.current", "89120\n")
        self.write(self.proc / "101" / "smaps_rollup", "Rss: 32 kB\nPss: 24 kB\n")

    def write(self, path, text):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def test_counts_child_scope_and_disappearing_worker(self):
        self.write(self.scope / "workers" / "cgroup.procs", "101\n102\n103\n")
        self.write(self.proc / "102" / "smaps_rollup", "Rss: 64 kB\nPss: 40 kB\n")
        self.write(self.proc / "999" / "smaps_rollup", "Rss: 99 kB\nPss: 99 kB\n")
        self.assertEqual(read_sample(self.scope, self.proc), (123, 89120, 3, 2, 96, 64))

    def test_rejects_incomplete_rollup(self):
        self.write(self.proc / "101" / "smaps_rollup", "Rss: 32 kB\n")
        with self.assertRaisesRegex(ValueError, "missing RSS or PSS"):
            read_sample(self.scope, self.proc)

    def test_rejects_empty_scope(self):
        self.write(self.scope / "cgroup.procs", "")
        with self.assertRaisesRegex(ValueError, "no visible processes"):
            read_sample(self.scope, self.proc)

    def test_rejects_inaccessible_pid_namespace(self):
        self.write(self.scope / "cgroup.procs", "0\n101\n")
        with self.assertRaisesRegex(ValueError, "PID namespace"):
            read_sample(self.scope, self.proc)


if __name__ == "__main__":
    unittest.main()
