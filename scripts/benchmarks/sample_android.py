#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only

"""Sample an Android app's PSS and thermal status through adb.

The script records the package's process PSS from ``dumpsys meminfo`` and the
system thermal status from ``dumpsys thermalservice``. For cold/warm startup,
use ``adb shell am start -W`` and record its TotalTime in the benchmark report;
that value is not a steady-state memory sample. Secondary app processes are
included by the package-level meminfo total when the platform reports them.
"""

import argparse
import csv
import re
import subprocess
import sys
import time
from pathlib import Path

FIELDS = ("elapsed_s", "pss_kib", "thermal_status")
PSS_SUMMARY = re.compile(r"^\s*TOTAL\s+PSS:\s*([0-9,]+)", re.IGNORECASE | re.MULTILINE)
PSS_ROW = re.compile(r"^\s*TOTAL\s*:\s*([0-9,]+)", re.IGNORECASE | re.MULTILINE)
THERMAL = re.compile(r"Thermal Status:\s*(\d+)")


def parse_pss_kib(text):
    matches = PSS_SUMMARY.findall(text) or PSS_ROW.findall(text)
    if not matches:
        raise ValueError("dumpsys meminfo has no TOTAL PSS line")
    return int(matches[-1].replace(",", ""))


def parse_thermal_status(text):
    match = THERMAL.search(text)
    return int(match.group(1)) if match else ""


def adb(adb_path, *arguments, timeout=20):
    return subprocess.run(
        [adb_path, *arguments],
        check=True,
        text=True,
        capture_output=True,
        timeout=timeout,
    ).stdout


def read_sample(adb_path, package):
    meminfo = adb(adb_path, "shell", "dumpsys", "meminfo", package)
    thermal = adb(adb_path, "shell", "dumpsys", "thermalservice")
    return parse_pss_kib(meminfo), parse_thermal_status(thermal)


def parse_arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--package", required=True)
    parser.add_argument("--samples", type=int, default=61)
    parser.add_argument("--interval", type=float, default=1.0)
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
            pss_kib, thermal_status = read_sample(arguments.adb, arguments.package)
            writer.writerow(
                {
                    "elapsed_s": round(elapsed, 3),
                    "pss_kib": pss_kib,
                    "thermal_status": thermal_status,
                }
            )
            if index + 1 < arguments.samples:
                deadline = start + (index + 1) * arguments.interval
                time.sleep(max(0, deadline - time.monotonic()))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1
    finally:
        if output_file is not None:
            output_file.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
