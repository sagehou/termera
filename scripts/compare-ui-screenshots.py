# SPDX-License-Identifier: GPL-3.0-only

"""Pair captures from Slint's framebuffer and Playwright at matching logical sizes."""

from pathlib import Path
import sys

from PIL import Image, ImageDraw, ImageFont


SCENES = {
    "01-connections-en-dark": (1280, 800),
    "11-compare-workspace-dark": (1280, 800),
    "12-compare-workspace-light": (1280, 800),
    "13-compare-mobile-light": (390, 844),
}


def compare(native: Path, web: Path, destination: Path) -> None:
    native_manifest = (native / "manifest.txt").read_text()
    web_manifest = (web / "manifest.txt").read_text()
    revisions = {line for manifest in (native_manifest, web_manifest)
                 for line in manifest.splitlines() if line.startswith("revision=")}
    if len(revisions) != 1:
        raise ValueError("captures must come from the same revision")

    destination.mkdir(parents=True, exist_ok=True)
    font = ImageFont.truetype("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 18)
    for name, (width, height) in SCENES.items():
        canvas = Image.new("RGB", (2 * width + 36, height + 52), "#e8edf1")
        caption = ImageDraw.Draw(canvas)
        for x, folder, client in ((12, native, "Native · Slint"),
                                  (width + 24, web, "Web · Chromium")):
            with Image.open(folder / f"{name}.png") as screenshot:
                if screenshot.size != (width, height):
                    raise ValueError(f"{client} {name} has unexpected dimensions {screenshot.size}")
                canvas.paste(screenshot.convert("RGB"), (x, 40))
            caption.text((x, 10), client, font=font, fill="#17232b")
        canvas.save(destination / f"{name}.png", optimize=True)

    (destination / "manifest.txt").write_text(
        f"== Native ==\n{native_manifest}\n== Web ==\n{web_manifest}"
    )


if __name__ == "__main__":
    compare(*(Path(arg) for arg in sys.argv[1:]))
