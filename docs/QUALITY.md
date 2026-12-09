# Performance, security and quality gates

## Performance goals

Validate these hypotheses with comparable reference and Termera measurements before setting platform-specific release targets. P03 provides the reproducible harness and a rehearsal. P22 owns reference hardware sampling and the benchmark report. [P22 / #19](https://github.com/sagehou/termera/issues/19) · [P22 evidence](evidence/p22/README.md)

The P22 increment adds deterministic component regressions for session counts, high-volume output, scrollback, result grids, monitoring, AI context, approvals, tenant isolation, path traversal and secret handling. It does not replace the matched reference-device measurements; those remain open and are listed with the required devices in the [P22 evidence](evidence/p22/README.md#reference-device-sampling-still-open).

Initial hypotheses to evaluate:
- Native idle memory should be materially lower than the reference application.
- Native idle CPU should be event-driven, with no continuous UI polling when idle.
- 10 active SSH sessions should use materially less total application memory than the reference application under an equivalent workload.
- 30 sessions must show bounded memory growth, with no unbounded output queues or mirror buffers.
- UI responsiveness must not be affected by protocol or database work.
- Terminal output must use bounded queues, batching, and backpressure; no per-byte UI redraw.
- Large lists and tables must use virtualized rendering.

Do not treat an absolute 60 MB idle target or a 30% reduction target as accepted until the reference baseline and measurement methodology are documented. Keep targets realistic for each OS and renderer.

## Reference hardware benchmark protocol

The [benchmark procedure](evidence/m0/benchmarks/README.md) pins the reference builds and documents workload, process and GPU accounting for each target.

Run the same published uniTerm release/build and the Termera proof build on the same physical machine, OS image, display scale, power profile, and workload. Record the exact commit, dependency versions, build profile, and benchmark script.

Required scenarios:
1. Cold start and warm start.
2. Warm idle after fonts, shaders, and caches settle.
3. One, 10, and 30 active terminal sessions.
4. High-volume terminal output with fixed terminal dimensions and scrollback budget.
5. Long scrollback and terminal resize/reflow.
6. Large virtualized tree/table (including 100k-row synthetic datasets).
7. Database result grid with a fixed result size.
8. File transfer progress and background monitoring.
9. Long-running soak and clean shutdown.

Record:
- Startup time and time to first interactive frame.
- Idle and scenario CPU usage.
- Memory for the complete process tree, plus GPU/native allocations where measurable.
- Input-to-render latency (p50/p95), frame time, and terminal output throughput.
- Per-session and total memory deltas.
- Queue depth, dropped/coalesced events, and cache sizes.

Platform measurement notes:
- Windows: process tree, Private Bytes, Working Set, commit, and GPU process allocations. Use [`sample_windows.ps1`](../scripts/benchmarks/sample_windows.ps1); GPU process counters are best effort and must not be added to process memory.
- macOS: application/helper process footprint and GPU allocations. Use [`sample_macos.py`](../scripts/benchmarks/sample_macos.py) for the `ps` tree and optional `vmmap -summary` footprint; attribute GPU memory with Instruments.
- Linux: RSS/PSS, renderer/helper processes, and GPU allocations. Use the cgroup v2 [`sample_linux.py`](../scripts/benchmarks/sample_linux.py) scope.
- Android: app PSS, startup, thermal behavior, and background/foreground lifecycle. Use [`sample_android.py`](../scripts/benchmarks/sample_android.py) and `am start -W`.

Never compare one app's main process against another app's full process tree. Do not hide helper processes, GPU allocations, or caches to make results look better.

## Automated regression suite

The deterministic bounds run in ordinary CI; the longer soak and physical-device sampling run on the [regression schedule](../.github/workflows/regression.yml), by manual dispatch, or when regression-suite and sampler files change.

| Bound | Executable check |
|---|---|
| 1, 10 and 30 sessions; bounded output queue; clean shutdown | `cargo test -p termera-session --test regression` |
| Reconnect storm bounded by the retry policy | same suite |
| 8 MiB terminal stream, 500-line scrollback and 40 resizes | `cargo test -p termera-terminal --features runtime --test regression` |
| 100k-row result grid, 65,536-row cap, 16-page cache | `cargo test -p termera-databases --test regression` |
| Context size, approval scope, single-use consent and redacted audit | `cargo test -p termera-ai --test regression` |
| Path traversal and foreign-owner local access | `cargo test -p termera-files --test security` |
| Monitoring demand and cache release | `cargo test -p termera-ops` |
| Sampler parsing and process-tree contracts | `python3 -B -m unittest discover -s scripts/benchmarks -p 'test_*.py'` |
| Test-build archive layout, notice and checksum | `python3 -B -m unittest discover -s scripts/test-build` |
| Ten-session bounded soak and clean shutdown | `cargo test -p termera-session --test regression` (5 seconds in CI; the schedule sets `TERMERA_SOAK_SECONDS=30`) |

Do not turn unstable wall-clock measurements into blocking thresholds. Bounded queue sizes, row limits, cache sizes, retained history, ownership checks and clean shutdown are stable enough to block; physical device latency, memory and GPU results are report evidence until the reference run is reproducible.

## Reliability

- Session cancellation and shutdown are deterministic.
- Reconnect logic is bounded and does not duplicate sessions.
- Output queues and caches have explicit limits.
- Database queries have timeout and cancellation.
- File transfers support cancellation and partial-failure reporting.
- Background work survives view changes but stops when the owning application/service shuts down.
- Crash recovery never silently replays destructive commands.

## Security

- Strict host-key verification by default.
- Secrets never appear in logs, crash reports, or plaintext exports.
- Agent tools use least privilege and configurable approval policies.
- Shell command execution is explicit and auditable.
- Web deployments enforce tenant isolation and server-side secret protection.
- Network services bind only to intended interfaces.
- Signed release artifacts and dependency/license review are required.

## Testing

- Unit tests for domain, protocol adapters, storage and policy.
- Integration tests using disposable SSH, database, container and Kubernetes fixtures.
- UI tests for navigation, accessibility, keyboard/IME and destructive confirmations.
- Cross-platform build matrix in GitHub Actions.
- Deterministic P22 bounds in normal CI; soak and sampling reports on the regression schedule.
- Long-running soak tests and resource regression reports.
- Feature parity matrix updated with test evidence.

## Release gate

A release additionally requires the procedure in [RELEASE.md](RELEASE.md) and the
open items in [the P23 evidence](evidence/p23/README.md#open-items) to be closed:
signed artifacts, published Corresponding Source, a rehearsed upgrade and
rollback, and device evidence for every advertised platform. The license and
notice inventory is generated by `tools/check_notices.py`, which CI runs, so an
unreviewed dependency cannot reach a tag unnoticed.
