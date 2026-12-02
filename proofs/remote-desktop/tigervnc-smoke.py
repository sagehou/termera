#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

import argparse
from contextlib import ExitStack
import os
from pathlib import Path
import select
import socket
import subprocess
import sys
import time


LOCAL_CLIPBOARD = "termera-local-clipboard"
REMOTE_CLIPBOARD = "termera-remote-clipboard"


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
    pressed = False

    def pointer_down(event):
        nonlocal pressed
        pressed = abs(event.x - 160) <= 2 and abs(event.y - 240) <= 2

    def pointer_up(_event):
        if pressed:
            window.configure(bg="#266cd1")

    def echo_clipboard():
        try:
            text = window.clipboard_get()
        except tk.TclError:
            text = None
        if text == LOCAL_CLIPBOARD:
            window.clipboard_clear()
            window.clipboard_append(REMOTE_CLIPBOARD)
        else:
            window.after(40, echo_clipboard)

    window.bind("<ButtonPress-1>", pointer_down)
    window.bind("<ButtonRelease-1>", pointer_up)
    window.bind("<KeyPress-F8>", lambda _event: window.configure(bg="#d37426"))
    window.bind("<KeyRelease-F8>", lambda _event: window.configure(bg="#873aba"))
    window.wait_visibility()
    window.focus_force()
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
    with ExitStack() as cleanup:
        read_fd, write_fd = os.pipe()
        try:
            try:
                server = subprocess.Popen([
                    "Xtigervnc", "-displayfd", str(write_fd), "-nolisten", "tcp",
                    "-localhost", "yes", "-SecurityTypes", "None", "-rfbport", str(port),
                    "-geometry", "640x480", "-depth", "24", "-noreset", "-desktop", "Termera test fixture",
                    "-AcceptSetDesktopSize", "1", "-ac",
                ], pass_fds=(write_fd,), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            finally:
                os.close(write_fd)
            cleanup.callback(stop, server)
            display_number = int(read_ready(read_fd))
        finally:
            os.close(read_fd)
        fixture_env = dict(os.environ, DISPLAY=f":{display_number}")
        fixture_env.pop("XAUTHORITY", None)
        clipboard = subprocess.Popen(
            ["tigervncconfig", "-nowin"], env=fixture_env,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        cleanup.callback(stop, clipboard)
        desktop = subprocess.Popen(
            [sys.executable, __file__, "--fixture"], env=fixture_env,
            stdout=subprocess.PIPE,
        )
        cleanup.callback(stop, desktop)
        cleanup.enter_context(desktop.stdout)
        if read_ready(desktop.stdout.fileno()) != "ready":
            raise RuntimeError("virtual desktop did not start")
        subprocess.run([binary, "--vnc-smoke", str(port)], check=True, timeout=30)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Verify Slint against a local TigerVNC desktop")
    parser.add_argument("binary", type=Path, nargs="?")
    parser.add_argument("--fixture", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.fixture:
        fixture()
    elif args.binary:
        check(args.binary.resolve(strict=True))
    else:
        parser.error("pass the path to the Slint proof binary")
