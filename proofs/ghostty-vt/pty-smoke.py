#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

import argparse
import errno
import fcntl
import os
from pathlib import Path
import pty
import select
import shutil
import signal
import struct
import subprocess
import tempfile
import termios
import time


def smoke(replay, command, ready, inputs, expected, screen, quit_keys, env):
    name = Path(command[0]).name
    pid, fd = pty.fork()
    if pid == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 640, 288))
        os.execvpe(command[0], command, env)

    transcript = bytearray()
    reaped = False
    deadline = time.monotonic() + 10

    def read():
        remaining = max(0, deadline - time.monotonic())
        if not select.select([fd], [], [], remaining)[0]:
            raise TimeoutError(f"{name} PTY timed out")
        try:
            data = os.read(fd, 8192)
        except OSError as exc:
            if exc.errno != errno.EIO:
                raise
            return b""
        if len(transcript) + len(data) > 1024 * 1024:
            raise RuntimeError(f"{name} PTY exceeded 1 MiB")
        return data

    def wait_for(marker):
        while marker not in transcript:
            data = read()
            if not data:
                raise RuntimeError(f"{name} ended before emitting the expected marker")
            transcript.extend(data)

    try:
        wait_for(ready)
        for keys, marker in inputs:
            os.write(fd, keys)
            wait_for(marker)
        subprocess.run([replay, expected, screen], input=transcript, check=True, timeout=10)
        os.write(fd, quit_keys)
        while read():
            pass
        _, status = os.waitpid(pid, 0)
        reaped = True
        if os.waitstatus_to_exitcode(status) != 0:
            raise RuntimeError(f"{name} did not exit normally")
    finally:
        os.close(fd)
        if not reaped:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)


def main():
    parser = argparse.ArgumentParser(description="Replay isolated PTY output through the Ghostty VT proof")
    parser.add_argument("replay", type=Path, help="path to the Rust replay example")
    args = parser.parse_args()
    replay = args.replay.resolve(strict=True)
    editor = shutil.which("vim") or shutil.which("vim.tiny")
    if editor is None:
        raise SystemExit("Install Vim or vim-tiny")
    with tempfile.TemporaryDirectory(prefix="termera-vt-") as work:
        root = Path(work)
        fixture = root / "sample.txt"
        fixture.write_text("TERMERA-VIM-ONE\nTERMERA-VIM-TWO\n", encoding="utf-8")
        env = dict(os.environ, TERM="xterm-256color", LC_ALL="C.UTF-8", HOME=work,
                   XDG_CONFIG_HOME=work, PS1="$ ", PROMPT_COMMAND="")
        for key in ("BASH_ENV", "ENV", "TMUX", "VIMINIT", "EXINIT", "HTOPRC"):
            env.pop(key, None)
        bash = ["bash", "--noprofile", "--norc", "-i"]
        tmux = ["tmux", "-S", str(root / "tmux.sock"), "-f", "/dev/null"]
        shell_test = [(b"printf '\\nTER%s\\n' MERA-SHELL\r", b"TERMERA-SHELL")]
        cases = [
            (bash, b"$ ", shell_test, "TERMERA-SHELL", "primary", b"exit\r"),
            (tmux + ["new-session", *bash], b"$ ", shell_test, "TERMERA-SHELL", "alternate", b"exit\r"),
            ([editor, "-Nu", "NONE", "-n", "-i", "NONE", str(fixture)], b"TERMERA-VIM-ONE",
             [], "TERMERA-VIM-TWO", "alternate", b":q!\r"),
            (["htop", "-C", "-d", "100", "-p", str(os.getpid())], b"Tasks",
             [], "Tasks", "alternate", b"q"),
        ]
        try:
            for command, ready, inputs, expected, screen, quit_keys in cases:
                smoke(replay, command, ready, inputs, expected, screen, quit_keys, env)
                print(f"{Path(command[0]).name}: {screen} viewport passed")
        finally:
            if (root / "tmux.sock").exists():
                subprocess.run(tmux + ["kill-server"], env=env, timeout=5, check=False,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


if __name__ == "__main__":
    main()
