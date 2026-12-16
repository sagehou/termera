# SPDX-License-Identifier: GPL-3.0-only

"""Capture Windows client-area frames and package the exact tested EXE."""

import os
import re
import struct
import subprocess
import sys
from dataclasses import replace
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "test-build"))
import package

RELEASE = ROOT / "target" / "release"
VIEWS = ("01-clean", "02-ssh", "03-ssh-local-files", "04-ssh-transfers", "05-settings")


def capture(exe, server, views):
    with subprocess.Popen([server], stdout=subprocess.PIPE, text=True) as fixture:
        try:
            endpoint = fixture.stdout.readline().strip()
            if not re.fullmatch(r"127\.0\.0\.1:[1-9]\d{0,4} SHA256:[A-Za-z0-9+/=]+", endpoint):
                raise ValueError("Expected a pinned disposable loopback SSH server")
            for percent in (100, 150):
                folder = views / str(percent)
                folder.mkdir(parents=True)
                env = dict(os.environ, SLINT_BACKEND="winit-software",
                           SLINT_SCALE_FACTOR=str(percent / 100),
                           TERMERA_VISUAL_LOOPBACK=endpoint, TERMERA_SCREENSHOT_DIR=str(folder))
                subprocess.run([exe, "--visual-smoke"], env=env, timeout=90, check=True)
                for view in VIEWS:
                    for lang in ("zh", "en"):
                        path = folder / f"{view}-{lang}.png"
                        with path.open("rb") as image:
                            header = image.read(24)
                        if not header.startswith(b"\x89PNG\r\n\x1a\n") or (
                            struct.unpack(">II", header[16:]) != (14 * percent, 9 * percent)
                        ):
                            raise ValueError(f"Wrong frame size or invalid PNG: {path}")
        finally:
            fixture.terminate()


def main():
    output = Path(os.environ["RUNNER_TEMP"])
    sha = os.environ["CANDIDATE_SHA"]
    views = output / "windows-views"
    exe = RELEASE / "termera.exe"
    capture(exe, RELEASE / "examples" / "web-ssh-fixture.exe", views)
    # Reuse the test-build legal files and checksums without describing a
    # normal terminal-only binary as having the optional visual harness.
    spec = package.PLATFORMS["windows-x64"]
    package.PLATFORMS["windows-x64"] = replace(
        spec, build=spec.build + ",shell-tests", features=spec.features + "; visual test harness"
    )
    archive, checksum = package.package(
        "windows-x64", package.workspace_version(), sha,
        [exe, RELEASE / "ghostty-vt.dll", RELEASE / "GHOSTTY-LICENSE"],
        output / "windows-package",
    )
    package.verify(archive, checksum)
    fonts_dir = Path(os.environ["WINDIR"]) / "Fonts"
    cjk_fonts = ", ".join(
        name for name in ("msyh.ttc", "simsun.ttc", "simhei.ttf", "Deng.ttf")
        if (fonts_dir / name).is_file()
    ) or "none of the probed built-in Simplified Chinese fonts"
    (views / "manifest.txt").write_text(
        f"commit={sha}\nexe_sha256={package.digest(exe)}\narchive_sha256={package.digest(archive)}\n"
        "Windows x64; Slint winit software client area; 1400x900 logical at 100% and 150% app scale.\n"
        "Clean in-memory profile, then pinned loopback SSH with a disposable echo server.\n"
        "Files use a temporary local directory. No external shell, remote transfer or physical DPI test.\n"
        f"Windows CJK font probe: {cjk_fonts}. Glyph completeness still needs screenshot review.\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
