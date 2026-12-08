# SPDX-License-Identifier: GPL-3.0-only

"""Tests for the locale catalog validator."""

import json
import tempfile
import unittest
from pathlib import Path

import check_locales

SPDX = "# SPDX-License-Identifier: GPL-3.0-only\n"


def write_catalog(root: Path, tag: str, body: str, complete: bool, label: str | None = None):
    file = f"{tag}.ftl"
    (root / file).write_text(SPDX + body)
    return {"tag": tag, "file": file, "label": label or tag, "complete": complete}


def write_manifest(root: Path, catalogs, fallback="en"):
    (root / "catalog.json").write_text(
        json.dumps({"fallback": fallback, "catalogs": catalogs})
    )
    return root


class LocaleValidation(unittest.TestCase):
    def test_accepts_partial_and_complete_catalogs(self):
        root = Path(tempfile.mkdtemp())
        catalogs = [
            write_catalog(root, "en", "title = Hello\n", True),
            write_catalog(root, "de", "title = Hallo\n", False),
        ]
        write_manifest(root, catalogs)
        self.assertEqual(check_locales.validate(root), [])

    def test_rejects_unknown_duplicate_and_variable_mismatch(self):
        root = Path(tempfile.mkdtemp())
        catalogs = [
            write_catalog(root, "en", "title = Hello { $name }\n", True),
            write_catalog(
                root,
                "de",
                "title = Hallo { $user }\nextra = Extra\n",
                False,
            ),
        ]
        write_manifest(root, catalogs)
        errors = check_locales.validate(root)
        self.assertTrue(any("unknown messages" in error for error in errors))
        self.assertTrue(any("unknown variables" in error for error in errors))

        duplicate_root = Path(tempfile.mkdtemp())
        duplicate = [
            write_catalog(duplicate_root, "en", "title = Hello\n", True),
            write_catalog(duplicate_root, "de", "title = Hallo\ntitle = Wieder\n", False),
        ]
        write_manifest(duplicate_root, duplicate)
        errors = check_locales.validate(duplicate_root)
        self.assertTrue(any("repeats message" in error for error in errors))

    def test_rejects_incomplete_complete_catalog_and_missing_fallback(self):
        root = Path(tempfile.mkdtemp())
        write_catalog(root, "en", "title = Hello\nsubtitle = World\n", True)
        en = {"tag": "en", "file": "en.ftl", "label": "English", "complete": True}
        write_manifest(root, [en])
        data = json.loads((root / "catalog.json").read_text())
        data["catalogs"].append(
            {"tag": "fr", "file": "fr.ftl", "label": "Français", "complete": True}
        )
        (root / "catalog.json").write_text(json.dumps(data))
        (root / "fr.ftl").write_text(SPDX + "title = Bonjour\n")
        errors = check_locales.validate(root)
        self.assertTrue(any("marked complete" in error for error in errors))

        data["fallback"] = "ja"
        (root / "catalog.json").write_text(json.dumps(data))
        errors = check_locales.validate(root)
        self.assertTrue(any("fallback" in error for error in errors))

    def test_repository_catalogs_are_valid(self):
        root = Path(__file__).resolve().parents[1] / "locales"
        self.assertEqual(check_locales.validate(root), [])
        rows = check_locales.coverage(root)
        self.assertGreaterEqual(len(rows), 2)
        self.assertTrue(any(complete for _, _, _, complete in rows))
        self.assertTrue(any(not complete for _, _, _, complete in rows))


if __name__ == "__main__":
    unittest.main()
