# Performance, security and quality gates

## Performance goals

Validate these hypotheses with comparable reference and Termera measurements before setting platform-specific release targets. P03 provides the reproducible harness and a rehearsal. P24G carries forward the outstanding P22 sampling for the first release targets. [P22 / #19](https://github.com/sagehou/termera/issues/19) · [P22 evidence](evidence/p22/README.md)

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

For comparative claims, run the same published uniTerm release/build and the Termera candidate on the same physical machine, OS image, display scale, power profile, and workload. Record the exact commit, dependency versions, build profile, and benchmark script.

Select applicable scenarios for each shipped workload. Keep synthetic stress separate from supported concurrency. Measure the browser and server separately under the documented Web session limits. macOS and Linux desktop samples are optional compatibility evidence.
For the additional Windows x64 desktop comparison use [Motty v0.4.93](https://github.com/t8y2/motty/releases/tag/v0.4.93), portable archive `motty-0.4.93-windows-amd64.zip`, SHA-256 `fcc6e037080ba63cab6c6d3880c780d5027b39738928e7ebb96cfae1df7157b8` from upstream release metadata. Keep uniTerm as a separate reference. Match grid, scrollback, font, SSH fixture and visible panes. Record private bytes, working set, CPU, GPU, input-to-paint latency and throughput separately. Compare sparse prompt edits and continuous scrolling as distinct workloads. Use at least five independent runs per build and metric with `scripts/benchmarks/compare_runs.py`. A renderer unit test cannot establish application performance. Physical comparisons are outstanding.

On manual test builds and same-repository draft PRs affecting the packaging workflow, a disposable Windows 2025 runner verifies both portable archives before launching each five times. The order alternates. Each process gets fresh data directories, a visible default window and five seconds to settle. The sampler records six process-tree observations a second apart. The artifact `windows-startup-samples` includes CSVs, window dimensions, digests and a comparison of the five per-launch medians. Incomplete CPU or GPU counters stay unreported. Default windows may differ in size and content. This diagnostic covers initial resource use only. The matched terminal workloads, sustained idle and device acceptance remain separate.

The native workflow records five alternating full and incremental VT runs per workload. Each run feeds 64 updates to a fresh 120×40 display and builds viewports from the pinned engine. Compare the raw microsecond totals for prompt edits and scrolling separately. The samples run in the Rust test profile and exclude transport, Slint, GPU and display latency. The renderer tests also compare every incremental frame against a second independently fed terminal across styles, alternate screens, scrolling and reflow.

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

The Windows native terminal smoke logs elapsed microseconds for 64 alternating 120×40 Slint model updates with a one-row prompt change. It asserts 39 retained glyph models and compares text with a full rebuild. This diagnostic uses a debug build and excludes parsing, transport, drawing and GPU presentation. Only reuse and correctness are pass conditions.

The Windows visual job checks the packaged executable with a disposable clean profile. After a five-second delay it takes six startup samples with the Windows sampler outside the process tree. The `windows-native-views` artifact includes `startup-tree.csv`, the EXE digest in `manifest.txt` and `review.html`. Extract the artifact before opening the review. It pairs local synthetic views with the four approved images loaded from the pinned public #94 commit on GitHub. This short hosted diagnostic cannot establish steady-state memory or parity.

## Automated regression suite

The deterministic bounds run in ordinary CI; the longer soak and physical-device sampling run on the [regression schedule](../.github/workflows/regression.yml), by manual dispatch, or when regression-suite and sampler files change.

| Bound | Executable check |
|---|---|
| 1, 10 and 30 sessions; bounded output queue; clean shutdown | `cargo test -p termera-session --test regression` |
| Reconnect storm bounded by the retry policy | same suite |
| 8 MiB terminal stream, 500-line scrollback and 40 resizes | `cargo test -p termera-terminal --features runtime --test regression` |
| 100k-row result grid, 65,536-row cap, 16-page cache | `cargo test -p termera-databases --test regression` |
| MCP queued cancellation, pending approval, in-flight drop, late replies, capacity and disconnect | `cargo test --locked -p termera-ai` including client unit tests and `--test mcp` integration cases |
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

P24G [#86](https://github.com/sagehou/termera/issues/86) records results in the [candidate register](evidence/p24/README.md#candidate-evidence-register). Use the [P0 matrix](PLATFORM_CAPABILITIES.md#p24-release-scope) and [release procedure](RELEASE.md) together. Test real services from the packaged clients. Automated component tests remain required alongside user journeys.

| Target | Required exercise | Pass condition |
|---|---|---|
| Shared | Repeat the MCP cancellation regression under contention. Test timeouts, owner changes, saturated queues, closed views, reconnect storms and shutdown. Seed synthetic secrets and inspect logs, traces and exports. | No lingering work, cross-owner data, secret or terminal content leaks, unbounded queues or silent replay. Repeated CI evidence resolves AI-CANCEL-1. |
| All clients | Create, edit, connect and remove a saved profile. Refuse a changed key, cancel a failed login and retry. Transfer both ways over SFTP, interrupt and retry. Exercise AI context selection, approval, refusal, expiry and cancellation. | Verify remote state and file hashes. An approved tool runs once for the selected owner and target. A denied or reused consent has no effect. Keyboard, touch, screen reader and locale checks match the target. |
| Windows x64 | Clean install, first launch, upgrade and uninstall. Exercise PowerShell, CMD and concurrent SSH tabs and splits. Search, paste, resize, move across mixed-DPI displays and compose text with an IME. Inspect host metrics and stored credential references. | Correct focus and shortcut routing, one commit per composition, independent shutdown, safe unavailable-store behavior and documented retain/erase outcomes. |
| Windows and Web | Drive PostgreSQL schema, query, bounded paging and cancellation. Select Docker and Kubernetes targets, stream logs, use authorized exec and confirm a supported lifecycle action. | Verify backend effects, stale approval rejection, permission errors, recovery after dropped streams and unknown outcomes without blind retry. |
| Android ARM64 | Install and upgrade a release-signed APK on a physical device. Rotate with soft keyboard and modifier bar, use touch selection, cancel and revoke picker grants. Switch networks, background, restrict battery and force process loss. | No duplicate input or out-of-grant access. Recover live sessions or offer fresh login. Retain profiles without persisting pending input. Record battery, heat and memory through a sustained session. |
| Docker Web | Fresh Linux host, HTTPS proxy, WSS, full VT cursor and alternate screen, selection, paste, reload and reauthentication. Test two users in one tenant and a second tenant. Revoke access during use. Stop with SIGTERM, restart and restore to an empty volume. | Deny foreign reads, writes, approvals and upgrades. Reattach only authorized live streams. Drain within the stop window, restore profiles and vault, and establish new SSH sessions after process loss. |

For each platform pin hardware, software, fixture, session count, duration and power settings before collecting repeated cold, warm, sustained output and recovery samples. Include multi-session Windows and separate Docker cgroup and browser costs. Save raw samples, spread, peaks, queue depths, post-close recovery and GPU measurement gaps. Establish a reproducible baseline first, review budgets and variance with the owner, then compare an equivalent candidate. Never infer a threshold from a hosted smoke. Keep long runs and devices on dedicated scheduled or manual workflows.
