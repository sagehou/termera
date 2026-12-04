#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

"""Sample process memory and cgroup v2 resource counters for one application."""

import argparse
import csv
import math
import sys
import time
from pathlib import Path


FIELDS = (
    "elapsed_s", "cpu_usage_usec", "cgroup_memory_bytes", "processes",
    "processes_read", "rss_kib", "pss_kib",
)


def read_memory(pid, proc):
    try:
        lines = (proc / str(pid) / "smaps_rollup").read_text().splitlines()
    except (FileNotFoundError, ProcessLookupError):
        return None
    totals = {}
    for line in lines:
        key, _, value = line.partition(":")
        if key in ("Rss", "Pss"):
            amount, unit = value.split()
            if unit != "kB":
                raise ValueError(f"unexpected memory unit for PID {pid}: {unit}")
            totals[key] = int(amount)
    if totals.keys() != {"Rss", "Pss"}:
        raise ValueError(f"missing RSS or PSS for PID {pid}")
    return totals["Rss"], totals["Pss"]


def read_sample(scope, proc=Path("/proc")):
    members_at_root = scope / "cgroup.procs"
    pids = {int(pid) for pid in members_at_root.read_text().split()}
    for members in sorted(scope.rglob("cgroup.procs")):
        if members == members_at_root:
            continue
        try:
            pids.update(int(pid) for pid in members.read_text().split())
        except FileNotFoundError:
            # A child scope can disappear while the application exits its workers.
            continue
    if 0 in pids:
        raise ValueError("some scope members are outside the sampler's PID namespace")
    if not pids:
        raise ValueError(f"application scope has no visible processes: {scope}")

    rss = pss = successful = 0
    for pid in sorted(pids):
        memory = read_memory(pid, proc)
        if memory is None:
            continue
        rss += memory[0]
        pss += memory[1]
        successful += 1

    cpu = dict(line.split() for line in (scope / "cpu.stat").read_text().splitlines())
    memory = int((scope / "memory.current").read_text())
    return int(cpu["usage_usec"]), memory, len(pids), successful, rss, pss


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cgroup", type=Path, help="path to a dedicated application scope")
    parser.add_argument("--samples", type=int, default=61, help="number of rows to collect")
    parser.add_argument("--interval", type=float, default=1, help="seconds between rows")
    args = parser.parse_args()
    if args.samples < 1 or not math.isfinite(args.interval) or args.interval <= 0:
        parser.error("samples and interval must be positive")

    scope = args.cgroup.resolve()
    if scope == Path("/sys/fs/cgroup"):
        parser.error("select a dedicated application scope below /sys/fs/cgroup")

    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(FIELDS)
    start = time.monotonic()
    try:
        for index in range(args.samples):
            delay = start + index * args.interval - time.monotonic()
            if delay > 0:
                time.sleep(delay)
            elapsed = time.monotonic() - start
            writer.writerow((f"{elapsed:.6f}", *read_sample(scope)))
            sys.stdout.flush()
    except (OSError, ValueError, KeyError) as error:
        parser.exit(1, f"sample failed: {error}\n")
    except KeyboardInterrupt:
        parser.exit(130, "sampling stopped\n")


if __name__ == "__main__":
    main()
