# SPDX-License-Identifier: GPL-3.0-only

import unittest
from unittest import mock

from sample_android import parse_pss_kib, parse_thermal_status, read_sample


class AndroidSamplerTests(unittest.TestCase):
    def test_pss_uses_the_package_total_line(self):
        self.assertEqual(
            parse_pss_kib(
                "** MEMINFO in pid 1234 [org.termera.app] **\n"
                "TOTAL:     45,678    40,000    5,678\n"
            ),
            45678,
        )
        self.assertEqual(
            parse_pss_kib(
                "Total PSS by process:\n"
                "     10,000K: org.termera.app (pid 1234)\n"
                "Total PSS:    10,000K\n"
            ),
            10000,
        )
        with self.assertRaisesRegex(ValueError, "no TOTAL PSS"):
            parse_pss_kib("Total PSS by process:\n")

    def test_thermal_status_is_optional(self):
        self.assertEqual(parse_thermal_status("Thermal Status: 3\n"), 3)
        self.assertEqual(parse_thermal_status("Thermal Status: 0\n"), 0)
        self.assertEqual(parse_thermal_status("no service\n"), "")

    def test_read_sample_combines_memory_and_thermal(self):
        def fake_adb(_adb, *arguments, timeout=20):
            if "meminfo" in arguments:
                return "TOTAL:     12,345    10,000\n"
            if "thermalservice" in arguments:
                return "Thermal Status: 2\n"
            raise AssertionError(arguments)

        with mock.patch("sample_android.adb", side_effect=fake_adb):
            self.assertEqual(read_sample("adb", "org.termera.app"), (12345, 2))


if __name__ == "__main__":
    unittest.main()
