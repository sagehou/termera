# M0 performance baseline

## Reference build

[P03 / #21](https://github.com/sagehou/termera/issues/21) uses [uniTerm v2.0.1](https://github.com/ys-ll/uniterm/releases/tag/v2.0.1), released 2026-11-29. The annotated tag resolves to `ddd57ed9adbe76adc72df275e8657c7bc999e93f`. Obtain the package from the upstream release and verify its SHA-256 before running it. [Release metadata](https://api.github.com/repos/ys-ll/uniterm/releases/tags/v2.0.1)

| Host | Artifact | SHA-256 |
|---|---|---|
| Windows x64 | `uniterm-windows-amd64-portable-v2.0.1.zip` | `b5f1724b7b4b8d3269644e6c2d9dd2ae4765e0e4dd509c2620a2c0af515b9360` |
| macOS ARM64 | `uniterm-darwin-arm64-v2.0.1.dmg` | `379882ced22a90038678fc02baf3c7720770a893be86568d6ddfee8baa8dd24e` |
| Linux x64 | `uniterm-linux-amd64-v2.0.1.tar.gz` | `18525bff8f20cadadccd37cd4f4c752e2d2139d9f75918ecaef765a1f61f8e09` |
| Android ARM64 | `uniterm-android-arm64-v2.0.1.apk` | `80ae1ceac98c9c76b79e19ce00024e7c7765aaf0ee7aa2d41b52ee0b0805f17d` |

Use `Get-FileHash -Algorithm SHA256 <file>` on Windows, `shasum -a 256 <file>` on macOS, and `sha256sum <file>` on Linux. Record physical hardware, RAM, GPU and driver, OS build, screen scale and refresh rate, and power mode in the [report template](../BENCHMARK_TEMPLATE.md). Repeat the same scenarios on the same physical host and settings for both products. Use each scenario's supported subset for a proof build and state any measured limitation. [Quality gates](../../../QUALITY.md)

On Linux, start the exact pinned uniTerm release in the benchmark user's desktop session before recording samples. Install the system WebKitGTK 4.1 runtime with its helper executables (`libwebkit2gtk-4.1-0` on Debian/Ubuntu). Record the session type and WebKitGTK package version. Check that the app opens and that process accounting includes every app-owned WebKit helper.

## Workloads

Use a disposable SSH server and database fixture on a dedicated local test host over a fixed network. Record versions, RTT and seed files. Use clean application profiles with sync, AI and automatic updates disabled. Set a fixed monospace font, font size, terminal grid and 10,000-line scrollback in both products. If a build lacks a control, record its actual setting and omit mismatched comparisons. Run each scenario at least three times. Retain raw time series, report median and min–max across runs, and report p50 and p95 for input and frame latency. Restart the application for each independent run.

| Scenario | Procedure |
|---|---|
| Cold and warm startup | Start from a reboot for each cold sample. For a warm sample, launch a second time after fully exiting the first instance. Time from launch to the first frame that responds to the same keyboard navigation action. Record a startup trace or fixed-rate screen capture and its resolution. |
| Warm idle | Open the saved profile list, wait 60 s for startup work to settle, then capture 60 s of CPU, memory and frame activity. |
| SSH sessions | Open 1, 10 and 30 interactive sessions at `80×24`. Wait 30 s. In each session print a line containing the digits 0–9 repeated eight times, once per second for 60 s. Measure the full process tree and confirm all sessions shut down cleanly. |
| Throughput and resize | In one session print 100,000 fixed 80-character ASCII lines without delays. Record elapsed time from the first line to a visible end marker. After scrollback fills, alternate between `80×24` and `200×60` 10 times, waiting 1 s per resize. Record input/frame latency, CPU and per-session memory. |
| Large tree/table and database grid | Use deterministic IDs `0` through `99999` and the same text field in every row. Load equivalent tree/table records, scroll 10 pages and jump to the end. For query results use `ORDER BY id`, fixed 100-row pages, and the same query/scroll actions. Record UI frame timing and RSS/PSS or their platform equivalents. |
| Transfer and monitoring | Generate a 256 MiB fixture with `dd if=/dev/zero of=fixture.bin bs=1M count=256` and record its hash. Transfer over SFTP with compression disabled. Record throughput, progress latency and peak memory. Repeat with host monitoring active at the same sampling interval. |
| Soak and shutdown | Keep 10 sessions running with the fixed once-per-second workload for 60 min. Retain CPU, memory and queue-depth trends. End sessions, close the app, and track all application-owned processes to exit. |

Run this fixed-rate workload in each fixture session.

```sh
python3 - <<'PY'
import time

line = "0123456789" * 8
for _ in range(60):
    print(line, flush=True)
    time.sleep(1)
PY
```

For throughput, use `python3 -c 'print(("0123456789" * 8 + "\n") * 100000, end="__END__\n", flush=True)'`. Measure input-to-render with the same instrument or high-frame-rate recording for both runs. Record queue depths only where the build exposes them. Use synthetic session and database data in all captures.

## Process and GPU accounting

- **Windows**. In a clean desktop session, identify the app process and descendant/helper processes using Process Explorer or a process-start trace. Match each Performance Monitor `Process` instance to `ID Process`. Sum Private Bytes and Working Set across the application process set and record commit and per-process GPU allocations where available. Cross-check for relaunched helpers before recording each run.
- **macOS**. Use `ps -axo pid,ppid,rss,comm` to enumerate the process tree and check app-owned helpers. Record each app/helper's physical footprint with Activity Monitor or `vmmap -summary`. Use Instruments for startup and frame timing and report GPU allocations with their attribution limits.
- **Linux**. Use a dedicated cgroup v2 scope, as below. Record full-process RSS and PSS, cgroup CPU and memory, and available app-owned DRM client/GPU statistics. Record display server mode, the compositor and which GPU measurements could be attributed to the app.
- **Android**. Record the device, OS build, thermal state, display refresh rate and ABI. Use `adb shell am start -W -n <package>/<activity>` for cold and warm startup observations and `adb shell dumpsys meminfo <package>` for process PSS. Include package-owned secondary processes. Capture frame timing with Perfetto and record `adb shell dumpsys thermalservice` before and after each workload. Exercise foreground/background recovery separately.

Identify helpers launched outside the main application process tree, including system service-mediated helpers. Account for them separately with the same inclusion rules for both products. Do not double-count the GPU/native figures with process memory. Run long enough for a meaningful idle sample and avoid collecting terminal contents, credentials or real database results.

### Sample a Linux scope

On a Linux host with cgroup v2 and a systemd user session, start one instance from the target desktop session. In one terminal, launch the app in a dedicated scope, then keep it open throughout the run.

```sh
systemd-run --user --scope --unit=termera-benchmark.scope --property=CPUAccounting=yes \
    --property=MemoryAccounting=yes /absolute/path/to/uniTerm
```

In another terminal, get the scope path and sample it. Check that the scope contains the expected app and helpers before starting the scenario. Keep the sampler outside the app scope.

```sh
scope=$(systemctl --user show -p ControlGroup --value termera-benchmark.scope)
test -n "$scope"
python3 scripts/benchmarks/sample_linux.py "/sys/fs/cgroup$scope" \
    --samples 61 --interval 1 > warm-idle-run-1.csv
```

The sampler reads `/proc/<pid>/smaps_rollup` for each member of the scope and nested scopes. Run in the same PID namespace with access to every application process. `cpu_usage_usec` is cumulative. Divide its change by elapsed microseconds for a CPU fraction of one logical core. `cgroup_memory_bytes` also includes cgroup-accounted cache and kernel memory. `rss_kib` may count shared pages more than once. Use `pss_kib` for comparisons of proportional process memory. A row where `processes_read < processes` has incomplete process memory because a process exited or became unavailable during sampling. Keep the row's raw data and exclude its RSS/PSS from summaries. A nonzero exit means the requested sample series is incomplete.

Verify the sampler with `python3 -B -m unittest discover -s scripts/benchmarks`. The tests cover nested scopes, exited workers, empty scopes, incomplete memory data and PID namespace visibility.

### Sample a macOS process tree

The macOS sampler follows `ps` children and optionally sums `vmmap -summary` physical footprints. It needs the application process IDs and any helper roots that the OS reparented; add each root with `--root`.

```sh
python3 scripts/benchmarks/sample_macos.py --root <app-pid> --root <helper-pid> \
    --samples 61 --interval 1 --footprint > macos-warm-idle-run-1.csv
```

RSS can double-count shared pages. Record the footprint separately and attribute GPU memory with Instruments/Metal; do not invent a process GPU number.

### Sample a Windows process tree

Run the PowerShell sampler from the desktop session that owns the app. It follows CIM parent links, sums Private Bytes and Working Set, and fills GPU process memory only when the `GPU Process Memory` counters expose a PID instance.

```powershell
./scripts/benchmarks/sample_windows.ps1 -RootProcessId <app-pid> -Samples 61 `
  -IntervalSeconds 1 -Output windows-warm-idle-run-1.csv
```

`cpu_cores` divides total process CPU seconds by elapsed seconds for a stable, fully read tree. One busy logical core is 1. The first sample and intervals with missing or changed processes are blank. Root exit or replacement ends the run. Check `processes_read` against `processes` before using the memory totals. Short-lived workers between samples still require a process trace.

Do not add `gpu_committed_bytes` to process memory. Leave it blank when the counter set is unavailable or no process matches.

### Sample an Android package

Use the package PSS and thermal status while the app is in the measured state. Record startup with `adb shell am start -W` and frame timing with Perfetto separately.

```sh
python3 scripts/benchmarks/sample_android.py --package org.termera.app \
    --samples 61 --interval 1 > android-idle-run-1.csv
```

The deterministic P22 component suite and the still-open physical-device matrix are recorded in [P22 evidence](../../p22/README.md).

## Evidence collected

- Verified the Linux x64 archive SHA-256 against the pinned release. Its payload is a 64-bit x86-64 ELF executable. The Windows, macOS and Android hashes above are publisher metadata.
- Four Linux sampler tests passed. Three CLI runs with synthetic scope membership and live parent/worker `smaps_rollup` entries accounted for both processes in all nine samples.
- On Debian 12.15 x64, uniTerm v2.0.1 mapped a window under Xvfb after the system WebKitGTK `2.50.6-1~deb12u2` package and its helper executables were installed. Run the app in a D-Bus session. A shared-library-only setup failed because `WebKitNetworkProcess` is launched by its system path. GTK reported software rendering in the virtual session.
- Three virtual runs used fresh profiles and waited five seconds after the X11 window mapped. Each collected six samples at nominal one-second intervals. For each sample, enumerate descendants of the app PID through `/proc/<pid>/stat` or `ps -eo pid,ppid,comm`, then sum `Rss` and `Pss` from their `smaps_rollup` files. The samples included three processes each: uniTerm, WebKitNetworkProcess and WebKitWebProcess. Run-median PSS was 595,171, 581,957 and 574,330 KiB. This short process-accounting rehearsal used Xvfb, software rendering, and parent/child membership because the container cgroup is read-only. [Raw virtual samples](uniterm-x11-virtual.csv)
- The development environment is a headless Linux container. Collect physical Windows, macOS, Linux and Android samples using this procedure and compare the Slint and VT proofs when available. No memory or startup target has been frozen. The `60 MB` and `30%` hypotheses in the quality gates remain open.
- P22 adds deterministic component bounds for sessions, terminal output, result grids, monitoring, AI context, approvals and file/tenant security, plus macOS, Windows and Android samplers. It does not add matched physical reference samples; [P22 evidence](../../p22/README.md) lists the missing devices and review steps.
