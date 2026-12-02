# Performance, security and quality gates

## Performance goals

These are targets to validate, not current claims. Establish baseline measurements on fixed reference hardware before tuning.

- Native idle memory: target below 60 MB on desktop, excluding OS-owned GPU/shared allocations where reported separately.
- Native idle CPU: effectively event-driven; no continuous UI polling when idle.
- 10 active SSH sessions: target at least 30% lower total application memory than the reference application under a documented equivalent workload.
- 30 sessions: bounded memory growth, no unbounded output queues or mirror buffers.
- UI responsiveness: no blocking protocol or database operation on the UI thread.
- Terminal output: bounded queues, batching, and backpressure; no per-byte UI redraw.
- Large lists and tables: virtualized rendering.

Targets must be revised if measurement methodology or platform behavior makes them invalid. Never hide process-tree memory or GPU allocations to make a target look better.

## Measurement protocol

Record OS/version, CPU, RAM, GPU, display scale, build profile, commit, workload, session count, terminal dimensions, scrollback size, and duration. Measure cold start, warm idle, one session, 10 sessions, 30 sessions, high-volume output, database result grids, and long-running soak tests.

On Windows measure the full process tree and WebView absence. On macOS include app and helper processes. On Linux include renderer and GPU allocations. Android measures app PSS and thermal behavior.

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
