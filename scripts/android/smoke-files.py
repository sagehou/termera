#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

from contextlib import contextmanager
import os
import re
import select
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
from pathlib import Path

ADB = sys.argv[1]
APK = sys.argv[2]
PACKAGE = "org.termera.app"
ROOT = "/sdcard/Documents/TermeraP15"
OUTSIDE = "/sdcard/Documents/TermeraP15-outside.txt"
LOG_TAG = "TermeraFilesSmoke"


def adb(*arguments, timeout=20):
    return subprocess.run(
        [ADB, *arguments], check=True, text=True, capture_output=True, timeout=timeout
    ).stdout


def wait_for(description, operation, timeout=60):
    cutoff = time.monotonic() + timeout
    while time.monotonic() < cutoff:
        if result := operation():
            return result
        time.sleep(1)
    raise RuntimeError(f"Timed out waiting for {description}")


def smoke_messages():
    messages = adb("logcat", "-d", "-s", f"{LOG_TAG}:I", "RustStdoutStderr:I", "AndroidRuntime:E")
    if any(error in messages for error in ("FAIL ", "Termera startup failed", "FATAL EXCEPTION")):
        raise RuntimeError(messages.strip())
    return messages


def wait_marker(marker):
    wait_for(marker, lambda: marker in smoke_messages(), 100)


def picker_visible():
    activities = adb("shell", "dumpsys", "activity", "activities")
    return any(
        "documentsui" in line.lower()
        for line in activities.splitlines()
        if "ResumedActivity" in line
    )


def cancel_picker():
    # DocumentsUI goes back through the initial directory stack before closing.
    for _ in range(5):
        if not picker_visible() or "select-picker" in smoke_messages():
            return
        adb("shell", "input", "keyevent", "4")
        time.sleep(1)
    if picker_visible() and "select-picker" not in smoke_messages():
        raise RuntimeError("System folder picker did not close")


def tap_button(labels):
    def find_button():
        path = "/sdcard/termera-files-smoke.xml"
        try:
            adb("shell", "rm", "-f", path)
            adb("shell", "uiautomator", "dump", path)
            layout = ET.fromstring(adb("exec-out", "cat", path))
        except (ET.ParseError, subprocess.CalledProcessError, subprocess.TimeoutExpired):
            return None
        for node in layout.iter("node"):
            if node.get("enabled") != "true" or node.get("text", "").casefold() not in labels:
                continue
            left, top, right, bottom = map(int, re.findall(r"\d+", node.attrib["bounds"]))
            return (str((left + right) // 2), str((top + bottom) // 2))
        return None

    coordinates = wait_for("/".join(labels), find_button)
    adb("shell", "input", "tap", *coordinates)


@contextmanager
def ssh_server():
    with subprocess.Popen(
        [sys.argv[3]], stdout=subprocess.PIPE, stdin=subprocess.PIPE,
        text=True, env={**os.environ, "TERMERA_FIXTURE_CUT": "1"},
    ) as server:
        try:
            if not select.select([server.stdout], [], [], 15)[0]:
                raise RuntimeError("SSH fixture startup timed out")
            match = re.fullmatch(
                r"127\.0\.0\.1:(\d+) (SHA256:[A-Za-z0-9+/]{43})",
                server.stdout.readline().strip(),
            )
            if not match:
                raise RuntimeError("Invalid SSH fixture endpoint")
            yield server, match[1], match[2]
        finally:
            if server.poll() is None:
                server.kill()
            server.wait(timeout=5)


def main():
    adb("wait-for-device", timeout=180)
    wait_for("Android boot", lambda: adb("shell", "getprop", "sys.boot_completed").strip() == "1", 210)
    adb("shell", "input", "keyevent", "82")
    adb("install", "-r", APK, timeout=90)
    adb("shell", "mkdir", "-p", f"{ROOT}/nested")
    adb("shell", f"for entry in $(seq 130); do touch {ROOT}/nested/file-$entry.txt; done")
    with tempfile.TemporaryDirectory() as temp:
        note = Path(temp) / "note.txt"
        note.write_bytes(b"Termera Android fixture\n")
        adb("push", str(note), f"{ROOT}/nested/note.txt")
        adb("push", str(note), OUTSIDE)

    with ssh_server() as (server, port, pin), ssh_server() as (_, other_port, _):
        adb("reverse", "tcp:38222", f"tcp:{port}")
        try:
            exercise(server, pin, other_port)
        finally:
            adb("reverse", "--remove", "tcp:38222")


def exercise(server, pin, other_port):
    adb("logcat", "-c")
    launch = adb(
        "shell", "am", "start", "-W", "-n", f"{PACKAGE}/.TermeraActivity",
        "--ez", f"{PACKAGE}.files_smoke", "true",
        "--es", f"{PACKAGE}.ssh_pin", pin,
    )
    print(launch.strip(), flush=True)
    if "Status: ok" not in launch:
        raise RuntimeError("Android did not start the Termera Activity")

    wait_marker("ssh-cut")
    server.stdin.write("cut\n")
    server.stdin.flush()
    wait_marker("ssh-rotate")
    adb("reverse", "tcp:38222", f"tcp:{other_port}")
    server.kill()
    wait_marker("ssh-pass")
    print("Android SSH and VT recovery smoke passed", flush=True)
    wait_marker("cancel-picker")
    wait_for("first system folder picker", picker_visible)
    cancel_picker()
    for marker in ("select-picker", "recover-picker"):
        wait_marker(marker)
        wait_for(f"system folder picker ({marker})", picker_visible)
        tap_button(("use this folder",))
        tap_button(("allow",))
    wait_marker("PASS")
    print("Android Files smoke passed")


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, subprocess.SubprocessError):
        for command in (
            ("logcat", "-b", "crash", "-d", "-t", "100"),
            ("logcat", "-d", "-s", f"{LOG_TAG}:I", "RustStdoutStderr:I", "AndroidRuntime:E",
             "ActivityTaskManager:I", "ActivityManager:I"),
            ("shell", "dumpsys", "activity", "activities"),
        ):
            try:
                print(adb(*command)[-12_000:], file=sys.stderr)
            except subprocess.SubprocessError as diagnostics_error:
                print(diagnostics_error, file=sys.stderr)
        raise
