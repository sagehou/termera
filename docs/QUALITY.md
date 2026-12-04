# Performance, security and quality gates

## Performance goals

Validate these hypotheses with comparable reference and Termera measurements before setting platform-specific release targets. P03 provides the reproducible harness and a rehearsal. P22 owns reference hardware sampling and the benchmark report. [P22 / #19](https://github.com/sagehou/termera/issues/19)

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
- Windows: process tree, Private Bytes, Working Set, commit, and GPU process allocations.
- macOS: application/helper process footprint and GPU allocations.
- Linux: RSS/PSS, renderer/helper processes, and GPU allocations.
- Android: app PSS, startup, thermal behavior, and background/foreground lifecycle.

Never compare one app's main process against another app's full process tree. Do not hide helper processes, GPU allocations, or caches to make results look better.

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
- Long-running soak tests and resource regression reports.
- Feature parity matrix updated with test evidence.
