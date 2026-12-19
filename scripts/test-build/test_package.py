#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

"""Tests for the unsigned test-build packaging tool."""

import contextlib
import io
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

import package

COMMIT = "0f765e7013fad139e72d3d3aff06186c1a292f68"
ROOT = Path(__file__).resolve().parents[2]


class WorkspaceVersionTests(unittest.TestCase):
    def test_reads_the_workspace_version_without_rewriting_it(self):
        version = package.workspace_version(ROOT)
        manifest = (ROOT / "Cargo.toml").read_text()
        self.assertIn(f'version = "{version}"', manifest)

    def test_a_missing_version_is_rejected(self):
        with tempfile.TemporaryDirectory() as folder:
            (Path(folder) / "Cargo.toml").write_text("[workspace]\nmembers = []\n")
            with self.assertRaises(ValueError):
                package.workspace_version(Path(folder))


class NamingTests(unittest.TestCase):
    def test_every_platform_names_its_archive_and_top_directory(self):
        for platform, spec in package.PLATFORMS.items():
            name = package.archive_name(platform, "0.1.0", COMMIT)
            self.assertTrue(name.endswith(spec.suffix), name)
            self.assertIn(platform, name)
            self.assertIn(COMMIT[:7], name)
            self.assertEqual(
                package.top_directory(platform, "0.1.0"), f"termera-test-0.1.0-{platform}"
            )

    def test_archive_suffixes_are_the_two_supported_formats(self):
        self.assertEqual({spec.suffix for spec in package.PLATFORMS.values()}, {".tar.gz", ".zip"})

    def test_the_tested_targets_match_the_documented_release_scope(self):
        self.assertEqual(
            set(package.PLATFORMS),
            {"linux-x64", "windows-x64", "macos-x64", "macos-arm64", "android-arm64", "web-container"},
        )


class NoticeTests(unittest.TestCase):
    def test_the_notice_says_unsigned_test_build_and_names_the_commit(self):
        for platform in package.PLATFORMS:
            text = package.notice(platform, "0.1.0", COMMIT, ["termera"])
            self.assertIn("Unsigned test build", text)
            self.assertIn(COMMIT, text)
            self.assertIn("Not production-ready", text)
            self.assertIn("closes no open item", text)
            self.assertIn(package.archive_name(platform, "0.1.0", COMMIT), text)

    def test_the_notice_states_the_signature_and_the_build_command(self):
        windows = package.notice("windows-x64", "0.1.0", COMMIT, ["termera.exe"])
        self.assertIn("unsigned", windows.lower())
        self.assertIn("cargo build --release --locked -p termera-native --features terminal", windows)
        android = package.notice("android-arm64", "0.1.0", COMMIT, ["termera-native.apk"])
        self.assertIn("debug-signed", android)
        self.assertIn("SSH password login", android)
        self.assertIn("Ghostty VT", android)
        self.assertIn("SFTP transfers up to 4 MiB", android)

    def test_the_notice_lists_the_packaged_files(self):
        notice = package.notice("linux-x64", "0.1.0", COMMIT, ["termera"])
        for expected in ("termera", *package.LEGAL_FILES):
            self.assertIn(f"  {expected}\n", notice)


class CollectTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.root = Path(self.folder.name)
        for name in package.LEGAL_FILES:
            (self.root / name).write_text("text\n")

    def output(self, name, data=b"binary"):
        path = self.root / "out" / name
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(data)
        return path

    def test_build_outputs_are_returned_in_a_stable_order(self):
        members = package.collect([self.output("zeta"), self.output("alpha")], self.root)
        self.assertEqual([name for name, _ in members], ["alpha", "zeta", *package.LEGAL_FILES])

    def test_an_empty_input_list_is_rejected(self):
        with self.assertRaises(ValueError):
            package.collect([], self.root)

    def test_a_missing_legal_file_is_rejected(self):
        (self.root / package.LEGAL_FILES[0]).unlink()
        with self.assertRaises(ValueError):
            package.collect([self.output("termera")], self.root)

    def test_a_duplicate_name_is_rejected(self):
        first = self.output("termera")
        second = self.root / "other" / "termera"
        second.parent.mkdir()
        second.write_bytes(b"different")
        with self.assertRaises(ValueError):
            package.collect([first, second], self.root)

    def test_a_hidden_or_unnamed_file_is_rejected(self):
        with self.assertRaises(ValueError):
            package.collect([self.output(".termera")], self.root)

    def test_an_input_cannot_replace_a_legal_file(self):
        with self.assertRaises(ValueError):
            package.collect([self.output("LICENSE")], self.root)


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.base = Path(self.folder.name)
        self.root = self.base / "repo"
        self.root.mkdir()
        for name in package.LEGAL_FILES:
            (self.root / name).write_text("legal\n")
        self.binary = self.base / "termera"
        self.binary.write_bytes(b"\x7fELF payload")

    def build(self, platform, output="dist"):
        inputs = [self.binary]
        if platform == "windows-x64":
            inputs = [self.base / name for name in ("termera.exe", "ghostty-vt.dll", "GHOSTTY-LICENSE")]
            for path in inputs:
                path.write_bytes(self.binary.read_bytes())
        return package.package(platform, "0.1.0", COMMIT, inputs, self.base / output, self.root)

    def test_windows_requires_the_terminal_runtime(self):
        with self.assertRaisesRegex(ValueError, "Ghostty DLL"):
            package.package("windows-x64", "0.1.0", COMMIT, [self.binary], self.base, self.root)

    def readme(self, archive, platform):
        top = package.top_directory(platform, "0.1.0")
        member = f"{top}/{package.README_NAME}"
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive) as opened:
                return opened.read(member)
        with tarfile.open(archive) as opened:
            return opened.extractfile(member).read()

    def test_the_checksum_matches_the_archive_bytes(self):
        archive, checksum = self.build("linux-x64")
        listed, _, named = checksum.read_text().strip().partition("  ")
        self.assertEqual(named, archive.name)
        self.assertEqual(listed, package.digest(archive))
        package.verify(archive, checksum)

    def test_a_tampered_archive_fails_verification(self):
        archive, checksum = self.build("linux-x64")
        archive.write_bytes(archive.read_bytes() + b"x")
        with self.assertRaises(ValueError):
            package.verify(archive, checksum)

    def test_a_checksum_for_another_archive_is_rejected(self):
        _, checksum = self.build("linux-x64")
        other, _ = self.build("windows-x64")
        with self.assertRaises(ValueError):
            package.verify(other, checksum)

    def test_the_tar_archive_carries_the_notice_and_the_legal_files(self):
        archive, _ = self.build("linux-x64")
        top = package.top_directory("linux-x64", "0.1.0")
        with tarfile.open(archive) as opened:
            self.assertEqual(
                sorted(opened.getnames()),
                sorted(f"{top}/{name}" for name in (package.README_NAME, self.binary.name, *package.LEGAL_FILES)),
            )

    def test_the_zip_archive_carries_the_notice_and_the_legal_files(self):
        archive, _ = self.build("windows-x64")
        top = package.top_directory("windows-x64", "0.1.0")
        with zipfile.ZipFile(archive) as opened:
            self.assertEqual(
                sorted(opened.namelist()),
                sorted(f"{top}/{name}" for name in (package.README_NAME, "termera.exe", "ghostty-vt.dll", "GHOSTTY-LICENSE", *package.LEGAL_FILES)),
            )
            self.assertEqual(opened.read(f"{top}/termera.exe"), b"\x7fELF payload")

    def test_the_same_inputs_produce_the_same_bytes(self):
        first, _ = self.build("macos-arm64", "a")
        second, _ = self.build("macos-arm64", "b")
        self.assertEqual(package.digest(first), package.digest(second))

    def test_every_platform_embeds_the_same_notice(self):
        for platform in package.PLATFORMS:
            archive, _ = self.build(platform, platform)
            files = ["GHOSTTY-LICENSE", "ghostty-vt.dll", "termera.exe"] if platform == "windows-x64" else ["termera"]
            self.assertEqual(
                self.readme(archive, platform),
                package.notice(platform, "0.1.0", COMMIT, files).encode(),
            )

    def test_an_unknown_platform_is_rejected(self):
        with self.assertRaises(ValueError):
            self.build("freebsd-x64")

    def test_a_malformed_version_or_commit_is_rejected(self):
        with self.assertRaises(ValueError):
            package.package("linux-x64", "0.1", COMMIT, [self.binary], self.base, self.root)
        with self.assertRaises(ValueError):
            package.package("linux-x64", "0.1.0", "not-a-sha", [self.binary], self.base, self.root)

    def test_a_missing_input_is_rejected(self):
        with self.assertRaises(ValueError):
            package.package(
                "linux-x64", "0.1.0", COMMIT, [self.base / "absent"], self.base, self.root
            )


class CommandLineTests(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.base = Path(self.folder.name)
        self.binary = self.base / "termera"
        self.binary.write_bytes(b"payload")

    def arguments(self):
        return [
            "--platform",
            "linux-x64",
            "--commit",
            COMMIT,
            "--output-dir",
            str(self.base / "dist"),
            "--root",
            str(ROOT),
            str(self.binary),
        ]

    def test_the_command_writes_a_checksum_and_prints_it(self):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            status = package.main(self.arguments())
        self.assertEqual(status, 0)
        archive = self.base / "dist" / f"termera-test-0.1.0-linux-x64-{COMMIT[:7]}.tar.gz"
        self.assertTrue(archive.is_file())
        self.assertIn(package.digest(archive), output.getvalue())

    def test_a_failed_request_exits_with_a_usage_error(self):
        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as raised:
                package.main(["--platform", "linux-x64"])
        self.assertEqual(raised.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
