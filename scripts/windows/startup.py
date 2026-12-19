# SPDX-License-Identifier: GPL-3.0-only
"""Hosted startup diagnostics with disposable profiles, no interactive sessions."""

import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile
import time
from zipfile import ZipFile

from evidence import summarize

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "benchmarks"))
from compare_runs import compare, load_run

MOTTY = "fcc6e037080ba63cab6c6d3880c780d5027b39738928e7ebb96cfae1df7157b8"
ROUNDS = 5
SAMPLES = 6


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def unpack(path, expected, destination, app):
    if digest(path) != expected:
        raise ValueError(f"unexpected {app} archive")
    with ZipFile(path) as archive:
        archive.extractall(destination)
    (exe,) = destination.rglob(f"{app}.exe")
    if app == "motty" and not (exe.parent / "motty-data").is_dir():
        raise ValueError("missing portable profile directory")
    return exe


def client_window(user, process):
    callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    user.EnumWindows.argtypes = (callback, wintypes.LPARAM)
    user.GetWindowThreadProcessId.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.DWORD))
    user.IsWindowVisible.argtypes = (wintypes.HWND,)
    user.GetClientRect.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.RECT))
    user.PostMessageW.argtypes = (wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)
    found = []

    @callback
    def inspect(hwnd, _):
        pid = wintypes.DWORD()
        user.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if pid.value == process.pid and user.IsWindowVisible(hwnd):
            rect = wintypes.RECT()
            if user.GetClientRect(hwnd, ctypes.byref(rect)) and rect.right >= 640 and rect.bottom >= 400:
                found.append((rect.right * rect.bottom, hwnd, rect.right, rect.bottom))
        return True

    deadline = time.monotonic() + 25
    while time.monotonic() < deadline and process.poll() is None:
        if not user.EnumWindows(inspect, 0):
            raise ctypes.WinError(ctypes.get_last_error())
        if found:
            _, hwnd, width, height = max(found)
            return hwnd, [width, height]
        time.sleep(0.1)
    raise RuntimeError(f"No visible application window, exit={process.poll()}")


def sample(user, exe, output):
    # Do not pass CI variables, credentials or the developer's app profile.
    env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "PATH", "COMSPEC", "PATHEXT")}
    for key in ("TEMP", "TMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TERMERA_DATA_DIR"):
        folder = exe.parent / "profile" / key
        folder.mkdir(parents=True, exist_ok=True)
        env[key] = str(folder)
    with subprocess.Popen([exe], cwd=exe.parent, env=env, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL, stdin=subprocess.DEVNULL) as process:
        try:
            client_window(user, process)
            time.sleep(5)
            hwnd, size = client_window(user, process)
            subprocess.run([
                "pwsh", "-NoProfile", "-NonInteractive", "-File",
                str(ROOT / "scripts" / "benchmarks" / "sample_windows.ps1"),
                "-RootProcessId", str(process.pid), "-Samples", str(SAMPLES),
                "-IntervalSeconds", "1", "-Output", str(output),
            ], check=True, timeout=45)
            if client_window(user, process) != (hwnd, size):
                raise RuntimeError("Window changed during measurement")
            metrics = summarize(output, SAMPLES)
            user.PostMessageW(hwnd, 0x0010, 0, 0)
            try:
                status = process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                status = "still running after close"
            return {"client_pixels": size, "close": status, "metrics": metrics}
        finally:
            if process.poll() is None:
                # Only the disposable process launched above. Some clients
                # minimize to the notification area on WM_CLOSE.
                process.kill()
                process.wait(timeout=10)


def compare_samples(output, context, results, revisions):
    if any(len(results[name]) != ROUNDS for name in ("motty", "termera")):
        raise ValueError("incomplete startup rounds")
    comparisons = {}
    for metric in ("private_bytes", "working_set_bytes", "cpu_cores", "gpu_committed_bytes"):
        pair = []
        for app in ("motty", "termera"):
            readings = [item["metrics"][metric] for item in results[app]]
            required = SAMPLES - 1 if metric == "cpu_cores" else SAMPLES
            if any(not value or value["n"] != required for value in readings):
                break
            run = dict(context, revision=revisions[app], metric=metric, direction="lower",
                       unit="cores" if metric == "cpu_cores" else "bytes",
                       samples=[value["median"] for value in readings])
            path = output / f"{app}-{metric}.json"
            path.write_text(json.dumps(run, indent=2), encoding="utf-8")
            pair.append(load_run(path))
        comparisons[metric] = compare(*pair) if len(pair) == 2 else None
    return comparisons


def main(folder, reference, output):
    if sys.platform != "win32" or os.environ.get("TERMERA_RUNNER_KIND") != "github-hosted":
        raise RuntimeError("Run only on an isolated hosted Windows worker")
    output.mkdir(parents=True)
    (candidate,) = folder.glob("*.zip")
    checksum, name = candidate.with_suffix(".zip.sha256").read_text().split()
    if candidate.name != name:
        raise ValueError("unexpected candidate checksum file")
    user = ctypes.WinDLL("user32", use_last_error=True)
    user.SetProcessDPIAware()
    builds = {"termera": (candidate, checksum), "motty": (reference, MOTTY)}
    revisions = {"termera": os.environ["TEST_BUILD_COMMIT"], "motty": "v0.4.93"}
    context = dict(scenario="hosted first-window resource use",
                   fixture="empty portable profile, 5s settle, median of six readings 1s apart",
                   machine=os.environ["GITHUB_RUN_ID"] + "-" + os.environ["GITHUB_RUN_ATTEMPT"],
                   software=platform.platform() + " " + os.environ.get("ImageVersion", ""),
                   configuration=f"default windows, {user.GetDpiForSystem()} dpi, no SSH")
    results = {app: [] for app in builds}
    for index in range(ROUNDS):
        order = ("motty", "termera") if index % 2 == 0 else ("termera", "motty")
        for app in order:
            with tempfile.TemporaryDirectory() as temp:
                exe = unpack(*builds[app], Path(temp), app)
                result = sample(user, exe, output / f"{app}-{index}.csv")
                results[app].append(result)
                print(app, index, json.dumps(result), flush=True)
    report = dict(context=context, revisions=revisions, results=results,
                  sha256={app: data[1] for app, data in builds.items()},
                  comparisons=compare_samples(output, context, results, revisions))
    (output / "startup.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps(report["comparisons"]))


if __name__ == "__main__":
    main(*map(Path, sys.argv[1:]))
