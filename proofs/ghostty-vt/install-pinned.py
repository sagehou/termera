#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

import argparse
import hashlib
import os
import platform
from pathlib import Path
import shutil
import subprocess
from zipfile import ZipFile


GHOSTTY_RELEASE = "https://release.files.ghostty.org/libghostty-vt/1.0.2"
# Digests from the minisign-verified release manifest.
SOURCE = ("libghostty-vt-1.0.2.tar.gz", "1dcafa8a3357f3a6bbf4f2696e61de611400c5469518716793dfffd35f008b3e")
DEPS = ("libghostty-vt-1.0.2-deps.tar.gz", "c56156dbea82fdf71f13bf0d704cdf4393b6a04208d7f9691e0d7f60c7f9ca4d")
WINDOWS = ("ghostty-vt-1.0.2-x86_64-windows-gnu.zip", "f16ec4c167631e7feb24b9793d1f4b8e9b922e959c900dee984b111bb94a8fa8")
MACOS = ("ghostty-vt-1.0.2.xcframework.zip", "15477209ce86ad1c944f217e925c84acf796ecc51aba7a935aaa1a7769890bd6")
ZIG_RELEASE = "https://ziglang.org/download/0.17.0"
ZIG = {
    "x86_64": "1cbe9df9f27e6b78d14ccbca43b6703a404ef79ef1c463de901d7f088d4e2026",
    "aarch64": "9e8d11661d4ae3bd57702a3832781e23ad151dde5798e16a5ccd503f65234ff8",
}


def fetch(cache, base, artifact):
    name, checksum = artifact
    path = cache / name
    if not path.is_file():
        partial = path.with_suffix(".partial")
        subprocess.run(
            ["curl", "--fail", "--silent", "--show-error", "--location",
             "--retry", "3", "--retry-all-errors", "--max-time", "180", f"{base}/{name}", "-o", partial],
            check=True, timeout=240,
        )
        partial.replace(path)
    with path.open("rb") as archive:
        if hashlib.file_digest(archive, "sha256").hexdigest() != checksum:
            raise SystemExit(f"Checksum mismatch for {path}; remove it and retry")
    return path


def install(prep, prefix, ndk, android_arch="aarch64"):
    system, arch = platform.system(), platform.machine().lower()
    if system == "Windows" and (arch in {"amd64", "x86_64"}):
        archive = fetch(prep, GHOSTTY_RELEASE, WINDOWS)
        with ZipFile(archive) as zip_file:
            zip_file.extractall(prep)
        shutil.copytree(prep / archive.stem, prefix, dirs_exist_ok=True)
    elif system == "Darwin":
        archive = fetch(prep, GHOSTTY_RELEASE, MACOS)
        with ZipFile(archive) as zip_file:
            zip_file.extractall(prep)
        macos = prep / "ghostty-vt.xcframework/macos-arm64_x86_64"
        library = macos / "libghostty-vt.a"
        subprocess.run(["lipo", library, "-verify_arch", "arm64", "x86_64"], check=True, timeout=10)
        shutil.copytree(macos / "Headers", prefix / "include", dirs_exist_ok=True)
        (prefix / "lib").mkdir(exist_ok=True)
        shutil.copy2(library, prefix / "lib")
    elif system == "Linux" and arch in ZIG:
        toolchain = f"zig-{arch}-linux-0.17.0"
        for archive in (
            fetch(prep, GHOSTTY_RELEASE, SOURCE),
            fetch(prep, GHOSTTY_RELEASE, DEPS),
            fetch(prep, ZIG_RELEASE, (toolchain + ".tar.xz", ZIG[arch])),
        ):
            subprocess.run(["tar", "-xf", archive, "-C", prep], check=True, timeout=60)
        command = [
            prep / toolchain / "zig", "build", "--prefix", prefix, "--system",
            prep / "libghostty-vt-1.0.2-deps", "-Doptimize=ReleaseFast", "-Dcpu=baseline",
        ]
        env = dict(os.environ, ZIG_GLOBAL_CACHE_DIR=str(prep / "zig-cache"))
        if ndk is not None:
            command.append(f"-Dtarget={android_arch}-linux-android")
            env["ANDROID_NDK_HOME"] = str(ndk.resolve(strict=True))
        subprocess.run(command, cwd=prep / "libghostty-vt-1.0.2", env=env, check=True, timeout=720)
        if ndk is not None:
            # APK native libraries require a .so basename. Shared linking isolates Skia's Wuffs.
            library = prefix / "lib/libghostty-vt.so"
            subprocess.run(
                ["patchelf", "--page-size", "16384", "--set-soname", library.name, library.resolve(strict=True)],
                check=True, timeout=20,
            )
    else:
        raise SystemExit(f"Unsupported proof build host: {system} {arch}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Install the pinned Ghostty VT proof library")
    parser.add_argument("prefix", type=Path, help="installation prefix for headers and libraries")
    parser.add_argument("--android-ndk", type=Path, help="cross-build for Android with this NDK")
    parser.add_argument("--android-arch", choices=["aarch64", "x86_64"], default="aarch64")
    args = parser.parse_args()
    if args.android_ndk and platform.system() != "Linux":
        parser.error("--android-ndk requires a Linux build host")
    prefix = args.prefix.resolve()
    prep = prefix.with_name(prefix.name + "-sources")
    prep.mkdir(parents=True, exist_ok=True)
    install(prep, prefix, args.android_ndk, args.android_arch)
