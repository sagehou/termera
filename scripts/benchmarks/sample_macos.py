#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

"""Sample a macOS process tree's RSS and physical footprint.

The sampler follows the app's descendants through ``ps`` and optionally sums
``vmmap -summary`` physical footprints. It does not attribute GPU allocations:
macOS exposes process GPU memory through Instruments and Metal tools that need
an interactive session and explicit device selection. Record that limitation in
the benchmark report instead of guessing a number.
"""

import argparse
import csv
import re
import subprocess
import sys
import time
from pathlib import Path

FIELDS = (
    "elapsed_s", "processes", "processes_read", "rss_kib", "footprint_kib",
)
SIZE = re.compile(r"Physical footprint:\s*([0-9.]+)\s*([KMG]?)(?:B)?")
MULTIPLIERS = {"": 1, "K": 1024, "M": 1024**2, "G": 1024**3}


def parse_process_table(text):
    """Parse ``ps -axo pid=,ppid=,rss=,comm=`` output."""
    processes = {}
    for line in text.splitlines():
        fields = line.split(maxsplit=3)
        if len(fields) < 3:
            continue
        try:
            pid, parent, rss = int(fields[0]), int(fields[1]), int(fields[2])
        except ValueError:
            continue
        name = fields[3] if len(fields) > 3 else ""
        processes[pid] = (parent, rss, name)
    return processes


def descendants(processes, roots):
    """Return the visible members of the process tree rooted at ``roots``."""
    children = {}
    for pid, (parent, _, _) in processes.items():
        children.setdefault(parent, []).append(pid)
    seen = set()
    stack = list(roots)
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        stack.extend(children.get(pid, []))
    return {pid for pid in seen if pid in processes}


def parse_footprint(text):
    """Return the physical footprint in KiB, or ``None`` when absent."""
    match = SIZE.search(text)
    if not match:
        return None
    return int(round(float(match.group(1)) * MULTIPLIERS[match.group(2)] / 1024))


def read_process_table(runner=subprocess.run):
    result = runner(
        ["ps", "-axo", "pid=,ppid=,rss=,comm="],
        check=True,
        text=True,
        capture_output=True,
        timeout=10,
    )
    return parse_process_table(result.stdout)


def read_footprint(pid, runner=subprocess.run):
    try:
        result = runner(
            ["vmmap", "-summary", str(pid)],
            check=True,
            text=True,
            capture_output=True,
            timeout=15,
        )
    except (FileNotFoundError, subprocess.CalledProcessError, subprocess.TimeoutExpired):
        return None
    return parse_footprint(result.stdout)


def read_sample(roots, footprint):
    processes = read_process_table()
    members = descendants(processes, roots)
    if not members:
        raise ValueError(f"no visible process tree for roots: {sorted(roots)}")
    rss = sum(processes[pid][1] for pid in members)
    read = len(members)
    footprint_kib = ""
    if footprint:
        values = [read_footprint(pid) for pid in sorted(members)]
        available = [value for value in values if value is not None]
        read = len(available)
        if available:
            footprint_kib = sum(available)
    return len(members), read, rss, footprint_kib


def parse_arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", action="append", type=int, required=True)
    parser.add_argument("--samples", type=int, default=61)
    parser.add_argument("--interval", type=float, default=1.0)
    parser.add_argument("--footprint", action="store_true")
    parser.add_argument("--output", type=Path)
    return parser.parse_args()


def main():
    arguments = parse_arguments()
    if arguments.samples < 1 or not 0.25 <= arguments.interval <= 60:
        print("samples must be positive and interval must be 0.25..60s", file=sys.stderr)
        return 2
    start = time.monotonic()
    output_file = None
    if arguments.output is None:
        destination = sys.stdout
    else:
        output_file = arguments.output.open("w", newline="")
        destination = output_file
    writer = csv.DictWriter(destination, fieldnames=FIELDS)
    writer.writeheader()
    try:
        for index in range(arguments.samples):
            elapsed = time.monotonic() - start
            processes, read, rss, footprint_kib = read_sample(
                arguments.root, arguments.footprint
            )
            writer.writerow(
                {
                    "elapsed_s": round(elapsed, 3),
                    "processes": processes,
                    "processes_read": read,
                    "rss_kib": rss,
                    "footprint_kib": footprint_kib,
                }
            )
            if index + 1 < arguments.samples:
                deadline = start + (index + 1) * arguments.interval
                time.sleep(max(0, deadline - time.monotonic()))
    except (OSError, ValueError) as error:
        print(error, file=sys.stderr)
        return 1
    finally:
        if output_file is not None:
            output_file.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
