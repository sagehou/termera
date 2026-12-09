# M0 benchmark report: <scenario/platform>

## Build and environment

- Product and commit:
- Reference application version/commit:
- OS and version:
- CPU / RAM / GPU:
- Display resolution / scale:
- Power profile:
- Build profile:
- Tool versions:
- Benchmark script/command:

## Workload

- Session count:
- Protocol/server:
- Terminal dimensions:
- Scrollback budget:
- Output fixture and duration:
- Other active features:
- Warm-up procedure:

## Measurements

| Metric | Run 1 | Run 2 | Run 3 | Median | Notes |
|---|---:|---:|---:|---:|---|
| Cold start | | | | | |
| Time to interactive | | | | | |
| Idle memory | | | | | |
| Scenario memory | | | | | |
| Idle CPU | | | | | |
| Scenario CPU | | | | | |
| Input latency p50 | | | | | |
| Input latency p95 | | | | | |
| Frame time p95 | | | | | |
| Terminal throughput | | | | | |
| GPU/native allocations | | | | | |

## Process accounting

Describe all included processes, helpers, GPU allocations, and platform-specific memory counters. Do not compare a single process against another application's full process tree.

Attach the raw sampler CSV. Linux uses `rss_kib`/`pss_kib`, macOS reports `rss_kib` and optional `footprint_kib`, Windows reports `private_bytes` and `working_set_bytes`, and Android reports `pss_kib` and `thermal_status`. Leave GPU fields blank when the platform cannot attribute memory to the application; never estimate them.

## Result and interpretation

Separate raw observations from interpretation. Explain variance, warm-up, caches, and limitations.

## Proposed target

Set or revise targets only after comparable baseline evidence exists.

## Artifacts

Link raw output, scripts, CI runs, and issue.
