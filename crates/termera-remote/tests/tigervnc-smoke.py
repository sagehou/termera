#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

"""Run the termera VNC provider against a disposable TigerVNC desktop.

The fixture uses VncAuth, a real RFB server, a real X clipboard and a Tk
window. It exits non-zero when the provider cannot obtain a frame or the
clipboard round trip fails.
"""

import argparse
import os
from pathlib import Path
import select
import socket
import subprocess
import sys
import tempfile
import time

PASSWORD = "termera-vnc-fixture"


def fixture():
    import tkinter as tk

    deadline = time.monotonic() + 3
    while True:
        try:
            window = tk.Tk()
            break
        except tk.TclError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(0.05)
    window.overrideredirect(True)
    window.geometry("640x480+0+0")
    window.configure(bg="#1fa290")

    def echo_clipboard():
        try:
            text = window.clipboard_get()
        except tk.TclError:
            text = None
        if text == "termera-local-clipboard":
            window.clipboard_clear()
            window.clipboard_append("termera-remote-clipboard")
        else:
            window.after(40, echo_clipboard)

    window.after(40, echo_clipboard)
    print("ready", flush=True)
    window.mainloop()


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=4)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=4)


def read_ready(fd):
    if not select.select([fd], [], [], 8)[0]:
        raise TimeoutError("virtual desktop readiness timed out")
    return os.read(fd, 64).strip().decode("ascii")


def check(binary):
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    with tempfile.TemporaryDirectory() as directory:
        password_file = Path(directory, "vnc-passwd")
        process = subprocess.run(
            ["tigervncpasswd", "-f"],
            input=PASSWORD.encode(),
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            check=True,
        )
        password_file.write_bytes(process.stdout)
        password_file.chmod(0o600)
        read_fd, write_fd = os.pipe()
        try:
            server = subprocess.Popen(
                [
                    "Xtigervnc",
                    "-displayfd",
                    str(write_fd),
                    "-nolisten",
                    "tcp",
                    "-localhost",
                    "yes",
                    "-SecurityTypes",
                    "VncAuth",
                    "-PasswordFile",
                    str(password_file),
                    "-rfbport",
                    str(port),
                    "-geometry",
                    "640x480",
                    "-depth",
                    "24",
                    "-noreset",
                    "-desktop",
                    "Termera VNC fixture",
                    "-AcceptSetDesktopSize",
                    "1",
                ],
                pass_fds=(write_fd,),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        finally:
            os.close(write_fd)
        try:
            display_number = int(read_ready(read_fd))
            environment = dict(os.environ, DISPLAY=f":{display_number}")
            environment.pop("XAUTHORITY", None)
            clipboard = subprocess.Popen(
                ["tigervncconfig", "-nowin"],
                env=environment,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            desktop = subprocess.Popen(
                [sys.executable, __file__, "--fixture"],
                env=environment,
                stdout=subprocess.PIPE,
            )
            try:
                if read_ready(desktop.stdout.fileno()) != "ready":
                    raise RuntimeError("Tk fixture did not start")
                result = subprocess.run(
                    [binary, str(port), PASSWORD],
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    timeout=40,
                    check=False,
                )
                if result.returncode != 0:
                    raise RuntimeError(
                        f"VNC smoke failed ({result.returncode}): "
                        + result.stderr.decode(errors="replace")
                    )
                output = result.stdout.decode(errors="replace")
                if "frame " not in output:
                    raise RuntimeError("VNC smoke did not print a frame")
                print(output.strip())
            finally:
                stop(desktop)
                stop(clipboard)
        finally:
            stop(server)
            os.close(read_fd)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path, nargs="?")
    parser.add_argument("--fixture", action="store_true", help=argparse.SUPPRESS)
    arguments = parser.parse_args()
    if arguments.fixture:
        fixture()
    elif arguments.binary:
        check(arguments.binary.resolve(strict=True))
    else:
        parser.error("pass the path to the vnc-smoke example")
