# SPDX-License-Identifier: GPL-3.0-only

"""Capture Windows client-area frames and package the exact tested EXE."""

import ctypes
import json
import os
import re
import struct
import subprocess
import sys
import tempfile
import threading
import time
from ctypes import wintypes
from dataclasses import replace
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from zipfile import ZipFile

from evidence import comparison, summarize

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "test-build"))
import package

RELEASE = ROOT / "target" / "release"
VIEWS = ("01-clean", "02-ssh", "03-ssh-local-files", "04-ssh-transfers", "05-settings",
         "06-ssh-ai-workbench", "07-ssh-conflict", "08-settings-terminal",
         "09-transfer-review", "10-settings-transfers", "11-monitor")


class VisualAiHandler(BaseHTTPRequestHandler):
    def log_message(self, _format, *_args):
        # The fixture does not log prompts or generated text.
        pass

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        try:
            self.connection.settimeout(5)
            length = int(self.headers.get("Content-Length", "0"))
            if not 0 < length <= 32768:
                raise ValueError("invalid length")
            body = json.loads(self.rfile.read(length))
            messages = body["messages"]
            if not isinstance(messages, list) or body["model"] != "fixture-local" or body.get("tools"):
                raise ValueError("unexpected model request")
            prompt = next(
                message["content"] for message in reversed(messages)
                if message["role"] == "user"
            )
            if not isinstance(prompt, str):
                raise ValueError("expected a text-only prompt")
            matches = [
                (token, reply) for token, reply in (
                    ("VERIFY-CHAT-A", "可先检查当前目录。 CHAT-A-ONLY\n```sh\nprintf DRAFT-ONLY\n```"),
                    ("VERIFY-CHAT-B", "预发会话是独立连接。 CHAT-B-ONLY"),
                ) if token in prompt
            ]
            if len(matches) != 1:
                raise ValueError("expected one fixture prompt")
            marker, reply = matches[0]
            transcript = json.dumps(messages)
            if "atlas-prod" in transcript or "atlas-staging" in transcript or "SSH session B" in transcript:
                raise ValueError("unexpected terminal content")
            if marker == "VERIFY-CHAT-A":
                if transcript.count("SSH session A") != 1 or "UNTRUSTED CONTENT" not in transcript:
                    raise ValueError("expected one explicitly reviewed excerpt")
            elif "SSH session A" in transcript or "UNTRUSTED CONTENT" in transcript:
                raise ValueError("excerpt leaked to another chat")
        except (KeyError, StopIteration, TypeError, ValueError, OSError):
            self.send_error(400, "Invalid visual fixture payload")
            return
        frame = json.dumps({"choices": [
            {"delta": {"content": reply}, "finish_reason": "stop", "index": 0}
        ]}, ensure_ascii=False)
        data = f"data: {frame}\n\ndata: [DONE]\n\n".encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def capture(exe, server, views):
    with ThreadingHTTPServer(("127.0.0.1", 0), VisualAiHandler) as ai:
        thread = threading.Thread(target=ai.serve_forever, daemon=True)
        thread.start()
        try:
            capture_ssh_and_ai(exe, server, views, ai.server_port)
        finally:
            ai.shutdown()
            thread.join(timeout=5)


def capture_ssh_and_ai(exe, server, views, ai_port):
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
                           TERMERA_VISUAL_LOOPBACK=endpoint, TERMERA_SCREENSHOT_DIR=str(folder),
                           TERMERA_VISUAL_AI_PORT=str(ai_port),
                           TERMERA_AI_ENDPOINT="", TERMERA_AI_MODELS="")
                subprocess.run([exe, "--visual-smoke"], env=env, timeout=90, check=True)
                for view in VIEWS:
                    for lang in ("zh", "en"):
                        path = folder / f"{view}-{lang}.png"
                        with path.open("rb") as image:
                            header = image.read(24)
                        if not header.startswith(b"\x89PNG\r\n\x1a\n") or (
                            struct.unpack(">II", header[16:]) != (1440 * percent // 100, 9 * percent)
                        ):
                            raise ValueError(f"Wrong frame size or invalid PNG: {path}")
        finally:
            fixture.terminate()


def probe_packaged_startup(archive, exe_digest, views):
    """Launch what users unzip, not a special screenshot or smoke entry point."""
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    window_callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    user32.EnumWindows.argtypes = (window_callback, wintypes.LPARAM)
    user32.GetWindowThreadProcessId.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.DWORD))
    user32.GetWindowThreadProcessId.restype = wintypes.DWORD
    user32.IsWindowVisible.argtypes = (wintypes.HWND,)
    user32.GetWindowTextW.argtypes = (wintypes.HWND, wintypes.LPWSTR, ctypes.c_int)
    user32.GetClientRect.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.RECT))
    user32.PostMessageW.argtypes = (wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)

    with tempfile.TemporaryDirectory(prefix="Termera Windows test ") as directory:
        unpacked = Path(directory) / "Extracted package"
        with ZipFile(archive) as candidate:
            candidate.extractall(unpacked)
        (packaged_exe,) = unpacked.glob("*/termera.exe")
        if package.digest(packaged_exe) != exe_digest:
            raise ValueError("The packaged EXE differs from the screenshot EXE")
        profile = Path(directory) / "Clean profile"
        env = dict(os.environ, TERMERA_DATA_DIR=str(profile))
        for variable in ("SLINT_BACKEND", "SLINT_SCALE_FACTOR", "TERMERA_VISUAL_LOOPBACK",
                         "TERMERA_SCREENSHOT_DIR", "TERMERA_VISUAL_AI_PORT", "TERMERA_AI_ENDPOINT", "TERMERA_AI_MODELS"):
            env.pop(variable, None)
        log = Path(directory) / "desktop-startup.log"
        with log.open("w+b") as output:
            process = subprocess.Popen([packaged_exe], cwd=packaged_exe.parent, env=env,
                                       stdout=output, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 30
                windows = []

                @window_callback
                def inspect(hwnd, _):
                    pid = wintypes.DWORD()
                    user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
                    if pid.value != process.pid or not user32.IsWindowVisible(hwnd):
                        return True
                    title = ctypes.create_unicode_buffer(256)
                    user32.GetWindowTextW(hwnd, title, len(title))
                    rect = wintypes.RECT()
                    if title.value == "Termera" and user32.GetClientRect(hwnd, ctypes.byref(rect)):
                        if rect.right > rect.left and rect.bottom > rect.top:
                            windows.append(hwnd)
                    return True

                while time.monotonic() < deadline and process.poll() is None:
                    windows.clear()
                    if not user32.EnumWindows(inspect, 0):
                        raise ctypes.WinError(ctypes.get_last_error())
                    if windows and (profile / "config.sqlite3").is_file():
                        # Short diagnostic on the actual packaged EXE. The sampler
                        # runs outside the app process tree and receives no secrets.
                        time.sleep(5)
                        sample = views / "startup-tree.csv"
                        subprocess.run([
                            "pwsh", "-NoProfile", "-NonInteractive", "-File",
                            str(ROOT / "scripts" / "benchmarks" / "sample_windows.ps1"),
                            "-RootProcessId", str(process.pid), "-Samples", "6",
                            "-IntervalSeconds", "1", "-Output", str(sample),
                        ], check=True, timeout=45)
                        print("Hosted startup process tree", json.dumps(summarize(sample, 6)))
                        # WM_CLOSE must pass through the application's normal UI event loop.
                        if not user32.PostMessageW(windows[0], 0x0010, 0, 0):
                            raise ctypes.WinError(ctypes.get_last_error())
                        if process.wait(timeout=10) == 0:
                            return
                        break
                    time.sleep(0.1)
                raise RuntimeError(f"Normal startup did not open and close a visible Termera window (exit {process.poll()})")
            except (RuntimeError, OSError, subprocess.TimeoutExpired):
                output.seek(0)
                print(output.read().decode("utf-8", errors="replace"), file=sys.stderr)
                raise
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=10)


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
    exe_digest = package.digest(exe)
    (views / "review.html").write_text(comparison(sha), encoding="utf-8")
    probe_packaged_startup(archive, exe_digest, views)
    fonts_dir = Path(os.environ["WINDIR"]) / "Fonts"
    cjk_fonts = ", ".join(
        name for name in ("msyh.ttc", "simsun.ttc", "simhei.ttf", "Deng.ttf")
        if (fonts_dir / name).is_file()
    ) or "none of the probed built-in Simplified Chinese fonts"
    (views / "manifest.txt").write_text(
        f"commit={sha}\nexe_sha256={exe_digest}\narchive_sha256={package.digest(archive)}\n"
        "Packaged EXE additionally opened and closed its visible Windows window with no test flag and a clean disk profile.\n"
        "startup-tree.csv covers six hosted samples after a five-second delay. No reference run or warm-idle verdict.\n"
        "Windows x64; Slint winit software client area; 1440x900 logical at 100% and 150% app scale.\n"
        "Clean in-memory profile, then two separate pinned loopback SSH tabs with a disposable echo server.\n"
        "The native AI dock used a disposable loopback text-only SSE model with two distinct chats.\n"
        "Files use a temporary local directory. No external shell, remote transfer or physical DPI test.\n"
        f"Windows CJK font probe: {cjk_fonts}. Glyph completeness still needs screenshot review.\n",
        encoding="utf-8",
    )


if __name__ == "__main__":
    main()
