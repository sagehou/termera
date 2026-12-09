# SPDX-License-Identifier: GPL-3.0-only

"""Tests for the third-party notices check."""

import unittest

import check_notices

REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def package(name, version, license, source=REGISTRY):
    return {"id": f"{name} {version}", "name": name, "version": version, "license": license, "source": source}


def graph(packages, edges):
    nodes = [{"id": item["id"], "deps": [str(edge) for edge in edges.get(item["name"], [])]} for item in packages]
    nodes.append({"id": "termera-native 0.1.0", "deps": [str(edge) for edge in edges.get("native", [])]})
    return {
        "packages": [*packages, {"id": "termera-native 0.1.0", "name": "termera-native", "version": "0.1.0", "license": "GPL-3.0-only", "source": None}],
        "resolve": {"nodes": nodes},
    }


def two_packages():
    tokio = package("tokio", "1.54.1", "MIT")
    slint = package("slint", "1.19.1", "GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0")
    return graph([tokio, slint], {"native": ["tokio 1.54.1", "slint 1.19.1"], "tokio": ["slint 1.19.1"]})


class InventoryTests(unittest.TestCase):
    def test_local_members_are_not_part_of_the_inventory(self):
        packages = check_notices.inventory({"linux": two_packages()})
        self.assertEqual([package["name"] for package in packages], ["slint", "tokio"])

    def test_unreachable_lockfile_crates_are_excluded(self):
        metadata = two_packages()
        unused = package("unused", "0.1.0", "MIT")
        metadata["packages"].append(unused)
        self.assertEqual(len(check_notices.inventory({"linux": metadata})), 2)

    def test_targets_are_unioned_and_sorted(self):
        metadata = two_packages()
        packages = check_notices.inventory({"windows": metadata, "linux": metadata})
        self.assertEqual(packages[1]["targets"], ["linux", "windows"])

    def test_a_license_file_crate_is_recognised(self):
        metadata = graph([package("webpki", "0.22.4", None)], {"native": ["webpki 0.22.4"]})
        packages = check_notices.inventory({"linux": metadata})
        self.assertEqual(packages[0]["license"], "ISC-style license file")

    def test_an_unknown_crate_without_a_license_is_reported(self):
        metadata = graph([package("mystery", "1.0.0", None)], {"native": ["mystery 1.0.0"]})
        packages = check_notices.inventory({"linux": metadata})
        self.assertIn("has no reviewed license", "\n".join(check_notices.violations(packages, "")))


class NoticesTests(unittest.TestCase):
    def test_rendered_notices_round_trip(self):
        packages = check_notices.inventory({"linux": two_packages()})
        self.assertEqual(check_notices.violations(packages, check_notices.render(packages)), [])

    def test_unreviewed_terms_are_rejected(self):
        metadata = graph([package("copyleft", "2.0.0", "GPL-2.0-only")], {"native": ["copyleft 2.0.0"]})
        packages = check_notices.inventory({"linux": metadata})
        self.assertIn("unreviewed terms GPL-2.0-only", "\n".join(check_notices.violations(packages, b"")))

    def test_a_missing_entry_is_reported(self):
        packages = check_notices.inventory({"linux": two_packages()})
        abandoned = check_notices.render(packages[:1])
        self.assertEqual(
            check_notices.violations(packages, abandoned),
            ["notices are missing tokio 1.54.1"],
        )

    def test_a_stale_entry_is_reported(self):
        packages = check_notices.inventory({"linux": two_packages()})
        stale = check_notices.render(packages) + "\n| `gone` | 1.0.0 | `MIT` | linux |\n"
        self.assertEqual(
            check_notices.violations(packages, stale),
            ["notices list gone 1.0.0, which no release target reaches"],
        )

    def test_every_allowed_expression_has_a_note(self):
        for expression, note in check_notices.ALLOWED.items():
            self.assertTrue(note.strip(), expression)
            self.assertNotIn("UNREVIEWED", note, expression)

    def test_release_targets_cover_every_advertised_platform(self):
        self.assertEqual(
            set(check_notices.TARGETS),
            {
                "x86_64-pc-windows-msvc",
                "x86_64-apple-darwin",
                "aarch64-apple-darwin",
                "x86_64-unknown-linux-gnu",
                "aarch64-unknown-linux-gnu",
                "aarch64-linux-android",
            },
        )


if __name__ == "__main__":
    unittest.main()
