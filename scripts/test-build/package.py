#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

"""Package one unsigned Termera test build and write its SHA-256 checksum.

The archive always carries `LICENSE` and `THIRD_PARTY_NOTICES.md` from the
repository root plus a `TEST-BUILD-README.txt` that states the commit, the
exact build command and the fact that the build is unsigned and is not a
release. Archive metadata is fixed, so the same inputs produce the same bytes.

This tool is packaging only: it never builds, signs or publishes anything.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import re
import sys
import tarfile
import tomllib
import zipfile
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
LEGAL_FILES = ("LICENSE", "THIRD_PARTY_NOTICES.md")
README_NAME = "TEST-BUILD-README.txt"
FIXED_TIME = "2020-01-01T00:00:00Z"
ZIP_TIME = (1980, 1, 1, 0, 0, 0)
VERSION = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.]+)?$")
COMMIT = re.compile(r"^[0-9a-f]{7,40}$")
NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")

SPEC = (
    "Unsigned test build. This is not a release: it is not signed, not "
    "notarised, not published and not supported. The README's "
    "“Not production-ready” status stands, and downloading or running it "
    "closes no open item in docs/evidence/p23/README.md."
)


@dataclass(frozen=True)
class Platform:
    label: str
    suffix: str
    build: str
    features: str
    requires: str
    signature: str


PLATFORMS = {
    "linux-x64": Platform(
        label="Linux x64",
        suffix=".tar.gz",
        build="cargo build --release --locked -p termera-native --features shell",
        features="workspace and Files; terminal fixtures only in smoke mode",
        requires="an X11 or Wayland session, Fontconfig, and the D-Bus library for Secret Service",
        signature="unsigned (no code signing on Linux)",
    ),
    "windows-x64": Platform(
        label="Windows x64",
        suffix=".zip",
        build="cargo build --release --locked -p termera-native --features terminal",
        features="Ghostty VT, SSH, PowerShell and CMD via ConPTY, workspace and Files",
        requires="Windows x64 with ConPTY and the included ghostty-vt.dll beside termera.exe",
        signature="unsigned (no Authenticode signature and no timestamp counter-signature)",
    ),
    "macos-x64": Platform(
        label="macOS Intel",
        suffix=".zip",
        build="cargo build --release --locked -p termera-native --features shell",
        features="workspace and Files; terminal fixtures only in smoke mode",
        requires="macOS 12 or later on Intel",
        signature="unsigned and not notarised (no Developer ID, no stapled ticket)",
    ),
    "macos-arm64": Platform(
        label="macOS Apple Silicon",
        suffix=".zip",
        build="cargo build --release --locked -p termera-native --features shell",
        features="workspace and Files; terminal fixtures only in smoke mode",
        requires="macOS 12 or later on Apple Silicon",
        signature="unsigned and not notarised (no Developer ID, no stapled ticket)",
    ),
    "android-arm64": Platform(
        label="Android ARM64",
        suffix=".zip",
        build="bash scripts/android/build-debug-apk.sh aarch64-linux-android",
        features="SSH password login, Ghostty VT, scoped Files, SFTP transfers up to 4 MiB and text preview (`terminal`)",
        requires="Android 8.0 (API 26) or later on an ARM64 device",
        signature="debug-signed with the throwaway CI debug keystore, not a release keystore",
    ),
    "web-container": Platform(
        label="Web container image",
        suffix=".tar.gz",
        build="docker build --file proofs/web/Dockerfile --target service",
        features="the Web service and its Svelte client, built with the `web-service` feature",
        requires="docker load, then the state directory and passphrase from docs/WEB_SERVICE.md",
        signature="an unsigned image digest (no registry signature, no published tag)",
    ),
}


def workspace_version(root: Path = ROOT) -> str:
    """Read `[workspace.package] version` without touching Cargo.lock."""
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    version = manifest.get("workspace", {}).get("package", {}).get("version")
    if not isinstance(version, str) or not VERSION.match(version):
        raise ValueError("Cargo.toml needs a plain semantic [workspace.package] version")
    return version


def archive_name(platform: str, version: str, commit: str) -> str:
    return f"termera-test-{version}-{platform}-{commit[:7]}{PLATFORMS[platform].suffix}"


def top_directory(platform: str, version: str) -> str:
    return f"termera-test-{version}-{platform}"


def collect(inputs, root: Path = ROOT) -> list[tuple[str, Path]]:
    """Return the build outputs sorted, followed by the legal files."""
    members: dict[str, Path] = {}
    for item in inputs:
        path = Path(item)
        if not path.is_file():
            raise ValueError(f"input is not a regular file: {path}")
        if not NAME.match(path.name):
            raise ValueError(f"unnamed or unsafe input file name: {path.name}")
        if path.name in members:
            raise ValueError(f"duplicate input file name: {path.name}")
        members[path.name] = path
    if not members:
        raise ValueError("an archive needs at least one build output")
    for legal in LEGAL_FILES:
        if not (root / legal).is_file():
            raise ValueError(f"missing {legal} under {root}")
        if legal in members:
            raise ValueError(f"{legal} is provided by the repository, not as an input")
    return [(name, members[name]) for name in sorted(members)] + [
        (name, root / name) for name in LEGAL_FILES
    ]


def outputs(members) -> list[str]:
    """The build outputs, without the legal files every archive carries."""
    return [name for name, _ in members if name not in LEGAL_FILES]


def notice(platform: str, version: str, commit: str, built: list[str]) -> str:
    """Describe one artifact to whoever downloads it."""
    spec = PLATFORMS[platform]
    archive = archive_name(platform, version, commit)
    contents = "".join(f"  {name}\n" for name in [README_NAME, *built, *LEGAL_FILES])
    return f"""Termera test build {version} — {spec.label}

{SPEC}

Commit:     {commit}
Repository: https://github.com/sagehou/termera/tree/{commit}
Version:    {version} ([workspace.package].version in Cargo.toml, unchanged)
Built with: {spec.build}
Features:   {spec.features}
Runtime:    {spec.requires}
Signature:  {spec.signature}
Packaged at: {FIXED_TIME} (fixed archive timestamps, not the build time)

Contents
{contents}
Verify the download
  sha256sum -c {archive}.sha256
  macOS: shasum -a 256 -c {archive}.sha256
  Windows: Get-FileHash {archive} -Algorithm SHA256, then compare with the file

Why this is not a release
  No signing identity is available, no artifact is published under a tag, and no
  physical-device acceptance run exists. docs/RELEASE.md names the signing,
  device and compliance items that still block a release; docs/evidence/p23/README.md
  tracks each one. TEST builds never close them.

Source
  GPLv3 §6 requires the Corresponding Source next to a conveyed binary. The
  commit above is the Corresponding Source for this build: the workspace
  manifests, `Cargo.lock`, `rust-toolchain.toml`, `scripts/` and every crate
  needed to rebuild it are in that tree. Publishing it for a released artifact
  is still open item LEGAL-1.
"""


def entries(members, text: str) -> list[tuple[str, bytes]]:
    """The notice first, then the build outputs, then the legal files."""
    return [(README_NAME, text.encode())] + [
        (name, source.read_bytes()) for name, source in members
    ]


def write_tar_gz(files, destination: Path, top: str) -> None:
    buffer = io.BytesIO()
    with gzip.GzipFile(fileobj=buffer, mode="wb", filename="", mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as archive:
            for name, data in files:
                info = tarfile.TarInfo(f"{top}/{name}")
                info.size = len(data)
                info.mtime = 0
                info.mode = 0o644
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                archive.addfile(info, io.BytesIO(data))
    destination.write_bytes(buffer.getvalue())


def write_zip(files, destination: Path, top: str) -> None:
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for name, data in files:
            info = zipfile.ZipInfo(f"{top}/{name}", date_time=ZIP_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 3
            info.external_attr = 0o644 << 16
            archive.writestr(info, data)
    destination.write_bytes(buffer.getvalue())


def package(platform, version, commit, inputs, output_dir, root: Path = ROOT) -> tuple[Path, Path]:
    """Write the archive and its checksum file; return both paths."""
    if platform not in PLATFORMS:
        raise ValueError(f"unknown platform {platform}; choose from {', '.join(sorted(PLATFORMS))}")
    for label, value, pattern in (("version", version, VERSION), ("commit", commit, COMMIT)):
        if not pattern.match(value):
            raise ValueError(f"invalid {label}: {value}")
    members = collect(inputs, root)
    if platform == "windows-x64":
        required = {"termera.exe", "ghostty-vt.dll", "GHOSTTY-LICENSE"}
        if required.difference(name for name, _ in members):
            raise ValueError("Windows builds require the executable, Ghostty DLL and license")
    files = entries(members, notice(platform, version, commit, outputs(members)))
    output_dir = Path(output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)
    archive = output_dir / archive_name(platform, version, commit)
    top = top_directory(platform, version)
    if PLATFORMS[platform].suffix == ".zip":
        write_zip(files, archive, top)
    else:
        write_tar_gz(files, archive, top)
    checksum = archive.with_name(archive.name + ".sha256")
    checksum.write_text(f"{digest(archive)}  {archive.name}\n")
    return archive, checksum


def digest(path: Path) -> str:
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify(archive: Path, checksum: Path) -> None:
    """Fail unless the checksum file names this archive and matches its bytes."""
    archive, checksum = Path(archive), Path(checksum)
    measured, _, named = checksum.read_text().strip().partition("  ")
    if named != archive.name:
        raise ValueError(f"{checksum.name} names {named!r}, not {archive.name!r}")
    actual = digest(archive)
    if measured != actual:
        raise ValueError(f"{archive.name} is {actual}, but {checksum.name} says {measured}")


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--platform", required=True, choices=sorted(PLATFORMS))
    parser.add_argument("--commit", required=True, help="full or short git commit")
    parser.add_argument("--output-dir", required=True, type=Path)
    parser.add_argument("--root", type=Path, default=ROOT, help="repository root for the legal files")
    parser.add_argument("--version", help="default: [workspace.package].version")
    parser.add_argument("inputs", nargs="+", type=Path, help="built files to place in the archive")
    args = parser.parse_args(argv)
    try:
        archive, checksum = package(
            args.platform,
            args.version or workspace_version(args.root),
            args.commit,
            args.inputs,
            args.output_dir,
            args.root,
        )
        verify(archive, checksum)
    except ValueError as error:
        parser.error(str(error))
    print(checksum.read_text().rstrip())
    return 0


if __name__ == "__main__":
    sys.exit(main())
