#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Compare repeat samples from a matched workload, without inventing a pass threshold."""

import argparse
import json
import math
from pathlib import Path


CONTEXT_FIELDS = (
    "scenario", "fixture", "machine", "software", "configuration",
    "metric", "unit", "direction",
)


def load_run(path):
    run = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(run, dict):
        raise ValueError("run must be a JSON object")
    if not isinstance(run.get("revision"), str) or not run["revision"].strip():
        raise ValueError("run must name its revision")
    for field in CONTEXT_FIELDS:
        if not isinstance(run.get(field), str) or not run[field].strip():
            raise ValueError(f"run must provide {field}")
    if run["direction"] not in {"lower", "higher"}:
        raise ValueError("direction must be lower or higher")
    samples = run.get("samples")
    if not isinstance(samples, list) or len(samples) < 5:
        raise ValueError("provide at least five independent repeat samples")
    try:
        valid = all(type(value) in (int, float) and math.isfinite(value) and value >= 0
                    for value in samples)
    except OverflowError:
        valid = False
    if not valid:
        raise ValueError("samples must be finite non-negative numbers")
    return run


def spread(samples):
    ordered = sorted(samples)
    mid = len(ordered) // 2
    median = ordered[mid] if len(ordered) % 2 else (
        ordered[mid - 1] + (ordered[mid] - ordered[mid - 1]) / 2
    )
    return {
        "n": len(ordered),
        "min": ordered[0],
        "median": median,
        "p95": ordered[math.ceil(0.95 * len(ordered)) - 1],
        "max": ordered[-1],
    }


def compare(baseline, candidate):
    mismatches = [key for key in CONTEXT_FIELDS if baseline[key] != candidate[key]]
    if mismatches:
        raise ValueError("unmatched measurement context: " + ", ".join(mismatches))
    if len(baseline["samples"]) != len(candidate["samples"]):
        raise ValueError("use the same number of repeats for both revisions")
    before, after = spread(baseline["samples"]), spread(candidate["samples"])
    base_median, next_median = before["median"], after["median"]
    better, worse = ((base_median, next_median) if baseline["direction"] == "lower"
                     else (next_median, base_median))
    ratio = better / worse if better > 0 and worse > 0 else None
    return {
        "context": {key: baseline[key] for key in CONTEXT_FIELDS},
        "baseline": {"revision": baseline["revision"], **before},
        "candidate": {"revision": candidate["revision"], **after},
        "median_improvement_factor": ratio if ratio is None or math.isfinite(ratio) else None,
        "observed_ranges_overlap": before["min"] <= after["max"] and after["min"] <= before["max"],
        "p95_of_repeats_not_individual_events": True,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    try:
        comparison = json.dumps(compare(load_run(args.baseline), load_run(args.candidate)),
                                indent=2, allow_nan=False)
    except (OSError, ValueError, OverflowError) as error:
        parser.exit(1, f"comparison failed: {error}\n")
    print(comparison)


if __name__ == "__main__":
    main()
