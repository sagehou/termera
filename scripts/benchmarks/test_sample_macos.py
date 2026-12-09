# SPDX-License-Identifier: GPL-3.0-only

import unittest
from unittest import mock

from sample_macos import descendants, parse_footprint, parse_process_table, read_sample


class MacSamplerTests(unittest.TestCase):
    def test_process_table_and_tree_follow_children(self):
        processes = parse_process_table(
            "  101     1  2048 /Applications/Termera.app/Contents/MacOS/Termera\n"
            "  102   101  4096 /Applications/Termera.app/Contents/Helpers/Helper\n"
            "  103   102  1024 network-helper\n"
            "  201     1  8192 unrelated\n"
        )
        self.assertEqual(processes[101], (1, 2048, "/Applications/Termera.app/Contents/MacOS/Termera"))
        self.assertEqual(descendants(processes, [101]), {101, 102, 103})
        self.assertEqual(descendants(processes, [102]), {102, 103})
        self.assertEqual(descendants(processes, [999]), set())

    def test_footprint_parses_kib_and_ignores_the_peak_line(self):
        self.assertEqual(parse_footprint("Physical footprint:         12.3M\n"), 12595)
        self.assertEqual(parse_footprint("Physical footprint: 0B\n"), 0)
        self.assertEqual(parse_footprint("Physical footprint: 4.5G\n"), 4718592)
        self.assertIsNone(parse_footprint("Physical footprint (peak): 99M\n"))
        self.assertIsNone(parse_footprint("no footprint here\n"))

    def test_sample_sums_visible_processes_and_optional_footprints(self):
        processes = {
            101: (1, 2048, "app"),
            102: (101, 4096, "helper"),
            201: (1, 8192, "unrelated"),
        }
        with (
            mock.patch("sample_macos.read_process_table", return_value=processes),
            mock.patch("sample_macos.read_footprint", return_value=1024),
        ):
            count, read, rss, footprint = read_sample([101], True)
        self.assertEqual((count, read, rss, footprint), (2, 2, 6144, 2048))

        with mock.patch("sample_macos.read_process_table", return_value=processes):
            count, read, rss, footprint = read_sample([101], False)
        self.assertEqual((count, read, rss, footprint), (2, 2, 6144, ""))

    def test_a_missing_root_is_an_error(self):
        with mock.patch("sample_macos.read_process_table", return_value={}):
            with self.assertRaisesRegex(ValueError, "no visible process tree"):
                read_sample([101], False)


if __name__ == "__main__":
    unittest.main()
