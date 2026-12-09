# P22 performance, reliability and security regression evidence

This is the review summary for [#19](https://github.com/sagehou/termera/issues/19). It records the executable regression increment, the hosted checks, and the real-device sampling that remains open. The product gates are in [QUALITY.md](../../QUALITY.md); the reference workload procedure is in [the M0 benchmark guide](../m0/benchmarks/README.md).

## Increment status

The deterministic component regression suite is implemented. It covers bounded session counts, high-volume terminal output and scrollback, a 100k-row result grid, monitoring demand/cache limits, AI context and approval bounds, path traversal, tenant isolation and secret handling. A short bounded session soak runs with the regression suite in ordinary CI. The longer soak and platform process-tree samplers are executable but run only on the regression schedule.

Matched physical reference-device sampling was not run in this environment. There is no physical Windows, macOS, Linux desktop or Android device, no GPU measurement surface, and no matched uniTerm installation in this headless container. The P03 / P05 follow-up therefore remains with the reference hardware owner; the exact missing devices and review steps are below.

## Deterministic checks

| Area | Test | What it demonstrates |
|---|---|---|
| Sessions | `termera-session/tests/regression.rs::session_counts_and_output_bursts_stay_bounded`, `ten_sessions_soak_keeps_output_bounded` | 1, 10 and 30 sessions accept high-volume output; the broadcast high-water mark stays at or below `OUTPUT_CAPACITY`; a slow subscriber sees a lag discontinuity; a ten-session short soak stays bounded; every transport closes cleanly and the stopped manager refuses a new session. |
| Reliability | `termera-session/tests/regression.rs::reconnect_storm_stays_within_the_retry_budget` | Thirty sessions lose their transport repeatedly; each stops after `max_retries`, records exactly the bounded reconnect count, and releases the worker. |
| Terminal | `termera-terminal/tests/regression.rs::high_volume_output_and_resize_stay_inside_the_scrollback_budget` | An 8 MiB, 100,000-line stream and 40 resize/reflow steps stay within the 500-line scrollback budget, leave a bounded viewport, and keep native grid memory below the configured hard limit. |
| Database grid | `termera-databases/tests/regression.rs::a_hundred_thousand_row_grid_stays_bounded_and_stops_at_its_limit` | A 100,000-row synthetic stream stops at the 65,536-row cap, keeps at most 16 cached pages, evicts old pages, reports truncation, and finishes deterministically. |
| Monitoring | `termera-ops/tests/regression.rs::watches_are_bounded_and_the_monitor_returns_to_idle`, `termera-ops/tests/host_monitor.rs::an_idle_monitor_retains_no_demand` and the monitor unit tests | Monitoring is demand-gated; the watch cap is enforced; the last watch removes cached snapshots and sampling; per-owner watch and audit state is bounded. |
| AI context | `termera-ai/tests/regression.rs::context_items_and_the_total_prompt_stay_bounded` | The context item count and total prompt size are bounded before a provider call. |
| AI security | `termera-ai/tests/regression.rs::secrets_are_refused_and_redacted_from_untrusted_data` | A credential-shaped attachment needs explicit authorization; tool output is redacted and framed as untrusted data. |
| AI approvals | `termera-ai/tests/regression.rs::approvals_and_audit_are_bounded_and_owner_scoped` | A plan cannot be approved by another owner; a consent is single-use; the audit ring is capped and its redacted detail does not contain the credential. |
| File security | `termera-files/tests/security.rs::file_names_reject_traversal_and_absolute_forms` | Empty, `.`, `..`, parent traversal, separators and absolute names are rejected before any filesystem call. |
| Tenant isolation | `termera-files/tests/security.rs::a_foreign_owner_cannot_read_or_list_the_selected_root` | A different owner cannot list or read through another owner's local root. |
| Transfer bounds | `termera-files/tests/local.rs::a_large_local_copy_publishes_complete_bytes_and_refuses_overwrite`, `crates/termera-databases/tests/workbench.rs::workbench_result_grid_and_transfer_are_bounded_and_round_trip` | Local copies and database exports are bounded, cancellable and do not publish partial or overwritten output. Existing SFTP, SCP, FTP/FTPS, WebDAV and S3 fixture suites remain the network-transfer evidence. |
| Storage/secret | `termera-security` vault tests, `termera-storage` persistence and configuration tests | Ciphertext is owner-bound; archives contain credential references, not plaintext secrets; tenant/user lookups return `not_found`. |
| Remote reliability | Existing `termera-session/tests/runtime.rs` lifecycle tests | Cancellation, timeout, resume without replay, bounded output and clean shutdown remain covered by the normal workspace suite. |
| Crash recovery | Existing SQLite transaction rollback, configuration archive replacement and sync journal restart tests | Interrupted work is not silently replayed; a tool consent is single-use and a transaction rolls back. A real process-kill/restart run on a physical desktop remains with P23. |

## Commands

Normal CI remains the blocking path:

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
python3 -B -m unittest discover -s scripts/benchmarks -p 'test_*.py'
```

Focused regression commands:

```sh
cargo test --locked -p termera-session --test regression
cargo test --locked -p termera-databases --test regression
cargo test --locked -p termera-ai --test regression
cargo test --locked -p termera-files --test security
cargo test --locked -p termera-terminal --features runtime --test regression
```

The session suite includes a five-second bounded soak by default. The scheduled workflow raises it to 30 seconds and asserts the queue high-water mark on every sample:

```sh
TERMERA_SOAK_SECONDS=30 \
  cargo test --locked -p termera-session --test regression \
    -- --nocapture --test-threads=1
```

The `.github/workflows/regression.yml` workflow runs the longer soak, the sampler tests and synthetic macOS/Windows process-tree samples on a schedule, by manual dispatch, or for a path-filtered pull request that changes the regression suite or samplers. It does not run for ordinary feature pull requests.

## Process-tree and GPU accounting

The samplers emit CSV for the report template; they do not decide whether a result is acceptable.

| Platform | Executable | Scope and limitation |
|---|---|---|
| Linux | `scripts/benchmarks/sample_linux.py` | A dedicated cgroup v2 scope, nested scopes, cgroup CPU/memory and `/proc` RSS/PSS. GPU/DRM counters remain a manual attribution step. |
| macOS | `scripts/benchmarks/sample_macos.py` | `ps` process tree, helper RSS and optional `vmmap -summary` physical footprint. GPU requires Instruments/Metal attribution. |
| Windows | `scripts/benchmarks/sample_windows.ps1` | CIM process tree, per-process Private Bytes and Working Set, and best-effort `GPU Process Memory` counters matched by PID instance. Missing counters are left blank rather than estimated. |
| Android | `scripts/benchmarks/sample_android.py` | Package PSS from `dumpsys meminfo` and thermal status from `dumpsys thermalservice`. Startup timing uses `am start -W` separately. |

Do not compare one product's main process against another product's helper tree. Record helper processes, GPU/native allocations and caches with the same inclusion rules for both products.

## Reference-device sampling still open

The following P03 / P05 follow-up has no matched evidence yet. Required devices and review steps:

| Scenario | Required device | How to produce the evidence | Status |
|---|---|---|---|
| Cold/warm startup, idle, 1/10/30 sessions | Physical Linux x64 desktop with a known GPU/driver | Dedicated cgroup scope + `sample_linux.py`; use the fixed workload in the M0 benchmark guide; three runs per scenario. | Missing physical device |
| Same scenarios | Physical Windows x64 desktop | `sample_windows.ps1` with Private Bytes, Working Set and GPU counters; `Get-FileHash` for the pinned uniTerm zip. | Missing physical device |
| Same scenarios | Physical macOS ARM64 and Intel | `sample_macos.py` with footprint and `ps`; use Instruments for startup/first-present and GPU attribution. | Missing physical device |
| Terminal throughput, resize, first-present latency, per-session memory | Same desktop targets | P05's synthetic 260 MiB/s feed, 0.32 ms resize and 0.22 ms frame-copy samples are engine-level, not whole-app; repeat with the Slint app and the reference app. | Whole-app measurement missing |
| Android PSS, startup and thermal | Physical Android ARM64 device | `sample_android.py`; record `am start -W`, Perfetto frame timing and thermal status before/after. | Missing device |
| Three comparable samples and target decision | Matched reference hardware | Retain raw series, report median and min–max, compare full process trees, then accept or revise the 60 MB / 30% hypotheses. | Not executed |

The 60 MB idle and 30% reduction hypotheses in [QUALITY.md](../../QUALITY.md) remain preliminary. They are not release targets until the matched reference run exists.

## Hosted checks

The checks below ran on the implementing pull request. This environment did not install dependencies, compile or run tests locally; hosted CI is the acceptance path.

Implementation commit: `170acf4` on [PR #74](https://github.com/sagehou/termera/pull/74). Every workflow run for that commit completed successfully. The report-only follow-up commit does not change code, so the pull request re-runs the same workflow set.

| Check | Run | Result |
|---|---|---|
| Rust workspace, Linux (format, check, Clippy, tests, Android ARM64, short soak) | [48195850028](https://github.com/sagehou/termera/actions/runs/48195850028) | success |
| Rust workspace, Windows and macOS | [48195850028](https://github.com/sagehou/termera/actions/runs/48195850028) | success |
| Terminal runtime, 8 MiB output/scrollback/resize regression | [48195850222](https://github.com/sagehou/termera/actions/runs/48195850222) | success |
| AI integration, context/approval/secret regression | [48195850216](https://github.com/sagehou/termera/actions/runs/48195850216) | success |
| Database providers, 100k-row grid regression | [48195850044](https://github.com/sagehou/termera/actions/runs/48195850044) | success |
| Files large directory and local transfer fixtures | [48195850342](https://github.com/sagehou/termera/actions/runs/48195850342) | success |
| Regression soak and platform samplers (30-second soak, macOS/Windows process trees) | [48195850069](https://github.com/sagehou/termera/actions/runs/48195850069) | success |
| Native shell Linux, Windows, macOS and Android ARM64 | [48195850463](https://github.com/sagehou/termera/actions/runs/48195850463) | success |

## Review steps

1. Review the deterministic tests and the new sampler scripts.
2. The path-filtered regression workflow has already run on this branch; keep its scheduled trigger for post-merge runs.
3. When physical reference devices are available, run the matched scenarios above, attach the CSV files and completed [report template](../m0/BENCHMARK_TEMPLATE.md), then accept or revise the target hypotheses.
4. Merging, issue closure and release decisions remain with the repository owner.
