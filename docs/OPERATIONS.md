# Host operations

`termera-ops` is the UI-independent operations layer for P18 [#17](https://github.com/sagehou/termera/issues/17). It adds three services:

| Service | Responsibility |
|---|---|
| `Monitor` / `MonitorWatch` | Bounded host metrics sampled only while a consumer holds a watch. |
| `Diagnostics` | Owner-authorized TCP reachability checks with deadlines, cancellation, and audit. |
| `Firewall` / `FirewallPlan` | firewalld and UFW previews with exact commands and single-use confirmation plans. |

The crate uses `termera-domain` for request scope and stable errors, the Rust standard library for time, processes, files and sockets, and the Windows SDK bindings on Windows. Host metrics are available on Linux and Windows. Firewall commands are Linux-only.

This increment covers monitoring, authorized connectivity diagnostics, and firewall management. Packet capture, SSH tunnels, temporary local services, notes and command history are documented below and remain later increments.

## Shared rules

- Every diagnostics and firewall call receives `termera_domain::RequestContext` (owner, monotonic deadline, cancellation predicate). The request is checked before dispatch, before local I/O, and between command steps.
- Monitoring carries an `Owner` on every watch and snapshot. A snapshot is visible only to the owner whose watch produced it.
- All audit entries are owner-scoped and are read with `AuditLog::entries(owner, after_sequence)`. Entries contain stable action and outcome codes plus a short detail string; credentials, command output, and payload bytes are never recorded.
- Returned lists use `BoundedList`: the caller sees the retained items, the number omitted, and whether the list was truncated. The native and Web clients must virtualize these lists rather than render an unbounded table.
- Local command execution uses a fixed argument vector, never a shell. `SystemRunner` bounds each stream to 64 KiB, kills the child at the timeout, and checks cancellation while waiting.

## Host monitoring

### Windows overview

In the Windows terminal build, choose **Activity → Monitor this PC**. The view retains 60 readings at two-second intervals. The sampler runs off the UI thread with one sample in flight and a single latest-value channel. Stop monitoring, leave Activity or close Termera to release the watch and clear history. A failed read stops sampling and distinguishes denied access. No SSH session or administrative command is involved.

`MonitorNote::SummaryOnly` marks the partial snapshot. Consumers must ignore non-overview fields, including per-core and swap values. [GetSystemTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getsystemtimes) measures busy time across the calling processor group on hosts with more than 64 logical processors. The kernel total includes idle time. [GlobalMemoryStatusEx](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-globalmemorystatusex) supplies physical totals. [GetIfTable2](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-getiftable2) supplies interface byte counters. The chart shows combined throughput scaled to its rolling peak, with receive and transmit rates displayed separately. Virtual adapters can count traffic more than once. A missing baseline, truncated interface list, counter reset or interface change produces a gap. No addresses or adapter aliases are displayed.

The adapter reuses Microsoft’s [windows-sys 0.101.0](https://docs.rs/crate/windows-sys/0.101.0) under MIT or Apache-2.0 and the [existing binding review](FILES.md). The locked release and checksum are unchanged. The Windows-only feature set adds IP Helper, NDIS, system information and threading. Unsafe calls are confined to the counter module. Its owned interface table is released with FreeMibTable and the traversal is capped at 4,096 SDK rows.

### Watch API

`Monitor::new(MonitorConfig)` selects the platform adapter. `Monitor::watch(owner)` registers one consumer and returns a `MonitorWatch`. `MonitorWatch::sample` returns a `MonitorReading` with:

- `snapshot`: the current `HostSnapshot` for the owner.
- `fresh`: whether this call performed a new sample.
- `next_sample_in`: how long until the interval permits another sample.

A sample before the interval returns the cached snapshot with `fresh = false`; it does not read `/proc` or run a command. This is the rate-limited model required by the issue. A view drives `sample` from its own timer or event loop; the service does not own a polling thread.

### Demand and shutdown

- The first watch for an owner records `monitor.started`; the last watch drop removes the owner entry, its cached snapshot, and its sequence, and records `monitor.stopped`.
- `Monitor::is_idle` and `watched_owners` expose demand. `active_watches` counts live watches.
- `Monitor::shutdown` marks the monitor closed, clears every cached snapshot, and records one stop entry per active owner. Existing watches receive `cancelled` from later samples; new watches receive `unavailable`.
- At most `MAX_MONITORED_OWNERS` owners can hold watches. Registration beyond that is `resource_exhausted` until a watch is dropped.
- The cache is per owner, so one owner's samples are never returned to another owner. Sequence numbers restart at one after the last watch drops, which is why a snapshot's owner and sequence are always read together.

### Intervals and limits

| Setting | Default | Allowed |
|---|---:|---|
| Sample interval | 5 s | 1 s through 1 h |
| Processes | 512 | 1 through 8192 |
| Ports | 512 | 1 through 8192 |
| Interfaces | 64 | 1 through 256 |
| Disks | 32 | 1 through 128 |
| Services | 256 | 1 through 2048 |
| CPU cores | 64 | 1 through 256 |

`MonitorConfig::validate` rejects an out-of-range interval or limit with `invalid_input`. Process and port entries beyond the limit are counted in `BoundedList::omitted`.

### Snapshot fields

| Field | Source and limits |
|---|---|
| `cpu` | `/proc/stat` aggregate and per-core utilization, `/proc/loadavg`, `/proc/uptime`. Utilization is computed from the delta between samples; the first sample reports `None` and the `cpu_baseline` note. |
| `memory` | `/proc/meminfo` memory and swap totals. `MemAvailable` is preferred; `MemFree + Buffers + Cached` is the fallback. |
| `disks` | `df -P -k`, with virtual filesystems removed. Total, used, available, and capacity are retained per mount. |
| `interfaces` | `/proc/net/dev` byte, error, and drop counters plus `/sys/class/net/<name>/operstate`, `mtu`, and `speed`. Interface addresses are not read in this increment. |
| `processes` | `/proc/<pid>/stat` and `/proc/<pid>/status`: pid, parent, command name, state, thread count, resident bytes, and uid. Resident bytes assume the common 4096-byte page size. Sorted by resident bytes and pid. |
| `ports` | `/proc/net/{tcp,tcp6,udp,udp6}`: listening TCP sockets and bound UDP sockets with address, family, port, and state. Socket holders are not resolved in this increment. |
| `services` | `systemctl list-units --type=service --all --no-pager --plain --no-legend --no-ask-password`, parsed into unit, load, active, sub, and description. |
| `notes` | Explicit limitations for this sample. Codes are stable strings such as `disk_usage_unavailable`, `service_inventory_unavailable`, `interface_addresses_unavailable`, `port_holders_unavailable`, and `process_scan_truncated`. |

The Linux source reads at most 65,536 `/proc` entries during a process scan. A scan that reaches the cap stops and adds `process_scan_truncated`. Commands run with a three-second timeout. Missing optional files or failed commands degrade to an empty list plus a note instead of failing the whole snapshot; an unreadable `/proc/stat` or `/proc/meminfo` returns `unavailable`.

### Platform support

| Platform | Host monitoring | Notes |
|---|---|---|
| Linux | Implemented | `/proc`, `/sys`, `df`, and `systemctl`; no elevation required for the default read set. Some counters are restricted by kernel settings. |
| macOS | Unsupported | A native `sysctl`, `host_statistics`, and `getifaddrs` adapter is required; the current increment returns `unsupported`. |
| Windows | Summary only | Local processor time, physical memory and up non-loopback interfaces. No inventory of processes, services, ports, disks or addresses. |
| Android | Unsupported | App sandboxes do not expose host-wide process, port, or service data. |
| Web | Server-side only | A browser cannot read local host metrics. A server deployment would use the host adapter under tenant scope; no browser-local claim is made. |

## Connectivity diagnostics

`Diagnostics` stores one authorization scope per owner. A scope is created with `Diagnostics::authorize(owner, targets)` and replaced atomically by another authorization for the same owner. `revoke` removes it. Each scope holds at most `MAX_DIAGNOSTIC_TARGETS` (64) targets, and at most `MAX_DIAGNOSTIC_SCOPES` (16) owners can be authorized at once.

A `DiagnosticTarget` is created from:

- a non-zero `TargetId`,
- a display label bounded to 64 characters with control bytes removed,
- a bare host name or IP literal (no scheme, path, whitespace, or control bytes), and
- a non-zero port.

`Diagnostics::check(request, target_id, options)` only accepts an ID from the request owner's scope. An unknown ID, an ID in another owner's scope, or a request from an owner without a scope returns `not_found` without resolving a name or opening a socket. The refusal is recorded in the caller's audit log.

The probe resolves the host through the operating system resolver and tries at most `MAX_RESOLVED_ADDRESSES` (8) addresses. TCP connect uses `TcpStream::connect_timeout`, and the socket is closed immediately after a successful connect. The result is one of:

| Outcome | Meaning |
|---|---|
| `reachable` | At least one resolved address accepted a TCP connection. |
| `refused` | The address answered with connection refused and no address accepted a connection. |
| `timed_out` | The total probe budget elapsed. |
| `unresolved` | The host did not resolve. |
| `unreachable` | Another network error prevented the connection. |

`DiagnosticOptions` bounds the timeout to 100 ms through 60 s (default 5 s). The effective timeout is the smaller of that value and the time remaining in the request deadline. Cancellation is checked before resolution, after resolution, and before each connection attempt. DNS resolution itself is delegated to the OS resolver and is not interruptible; use IP literals when the caller cannot tolerate resolver latency. A reachability check does not authenticate, negotiate TLS, or send application data.

### Authorization scope

- The scope is an explicit allowlist. There is no API that accepts an arbitrary host at check time.
- A server deployment must build the scope from server-approved saved resources and must not accept browser-supplied hosts. The scope is a defense against accidental probes, not a replacement for server-side resource authorization.
- A foreign owner sees `not_found`, not `permission_denied`, so a target's existence is not disclosed across owners.
- Audit entries use the action `diagnostics.authorize`, `diagnostics.revoke`, or `diagnostics.check`. A check outcome is the stable outcome or error code.

## Firewall management

`Firewall` is a Linux command adapter for firewalld or UFW. `Firewall::new` selects the backend explicitly; `Firewall::detect` uses read-only state commands and prefers firewalld. `FirewallBackendKind::supported_on` reports whether the current increment has an adapter for a platform.

| Backend | Allow | Deny | Services | Persistent | Status read |
|---|:---:|:---:|:---:|:---:|---|
| firewalld | yes | no | yes | yes, permanent configuration plus reload | `--state`, `--list-ports`, `--list-services` |
| UFW | yes | yes | yes | rules apply immediately and persist through UFW | `ufw status` |

firewalld has no direct deny rule in the exposed operation set, so a deny preview is refused with `unsupported` before a plan exists. The adapter operates on firewalld's default zone only. Rich rules, source addresses, zones, and rate limits are later increments.

### Exact commands

| Change | firewalld commands | UFW commands |
|---|---|---|
| Allow TCP port 8080 | `firewall-cmd --permanent --add-port=8080/tcp`; `firewall-cmd --reload` | `ufw allow 8080/tcp` |
| Deny TCP port 8080 | unsupported | `ufw deny 8080/tcp` |
| Remove an allow rule for 8080/tcp | `firewall-cmd --permanent --remove-port=8080/tcp`; `firewall-cmd --reload` | `ufw delete allow 8080/tcp` |
| Allow service `ssh` | `firewall-cmd --permanent --add-service=ssh`; `firewall-cmd --reload` | `ufw allow ssh` |
| Deny service `ssh` | unsupported | `ufw deny ssh` |
| Remove an allow rule for `ssh` | `firewall-cmd --permanent --remove-service=ssh`; `firewall-cmd --reload` | `ufw delete allow ssh` |

The plan's `commands()` accessor returns this vector exactly as it will be spawned. The effect string names the rule, protocol, default zone, and the firewalld reload consequence: a reload discards runtime-only rules that are not part of the permanent configuration.

### Preview, confirmation, and single use

A mutation is a two-call operation:

1. `Firewall::preview(request, change)` validates the rule and captures the command vector, effect, owner, backend, creation time, and expiry. It **runs no command**. It records `firewall.preview`.
2. `Firewall::apply(request, plan)` runs the commands only after the caller has presented the plan to the operator and the operator explicitly confirmed it. The preview API carries no implicit consent; the native or Web confirmation dialog is responsible for the explicit approval step.

The confirmation plan is bound to:

- the owner and the exact change,
- the backend and the exact command vector (signature),
- the service instance that created it, and
- an expiry instant.

Plans default to a two-minute lifetime. A preview service keeps at most `MAX_FIREWALL_PLANS` (32) unconsumed plans and purges expired entries before adding one. `apply` removes the registry entry before running the first command, so a plan cannot be replayed. A foreign owner receives `permission_denied`; a foreign instance, a missing signature, or a mismatched backend receives `invalid_input`; an expired plan receives `deadline_exceeded`.

### Failure handling

| Condition | Result |
|---|---|
| Cancellation or deadline before the first command | `cancelled` or `deadline_exceeded`; no command ran. |
| Command reports permission denied or must be root | `permission_denied`; the audit entry records the failure. |
| First command succeeds, a later command fails or is cancelled | `outcome_unknown`; the audit entry records the partial outcome. |
| Command is missing or cannot be spawned | `unsupported` or `unavailable`. |
| All commands succeed | `FirewallApplied` with the plan ID, backend, change, and completed step count. |

The firewalld adapter uses two steps, so a successful `--permanent` edit followed by a failed `--reload` is a partial outcome. The UI must show the last confirmed state and offer a status refresh before repeating the mutation. A permission error keeps the draft and names the access step.

### Command safety and permissions

- Operations are typed: protocol, port, action, and service name are validated before a plan is built. Ports must be non-zero; service names are limited to alphanumerics, `_`, `-`, and `.`, must start with an alphanumeric, `_`, or `.`, and cannot begin with an option-like `-`.
- Commands are spawned without a shell and without string interpolation into a shell. The only interpolated values are the validated rule specification and service name inside one argument.
- The adapter does not request privileges, cache credentials, or run `sudo`. firewalld and UFW return their own authorization errors, which are mapped to domain errors.
- Status reads are also owner-scoped through `RequestContext` and cancellation. They do not mutate the host.

## Packet capture permissions and platform differences

Packet capture is not implemented in this increment. The feature matrix keeps it at `validating`, and a capture API must not be offered until the following boundaries are implemented and tested:

| Platform | Required access | Boundary |
|---|---|---|
| Linux | Root or `CAP_NET_RAW`; libpcap; an interface chosen by the operator | A privileged helper or a documented capability prompt; capture duration and byte limits; no capture in the default desktop process. |
| macOS | Root or membership in the BPF device group (`/dev/bpf*`); system permission prompts | Signed helper or explicit device access; sandbox entitlements may forbid it. |
| Windows | Npcap or a compatible capture driver installed with administrator rights | Driver redistribution and license review; elevation prompt; no silent install. |
| Android | Not available to normal apps | Do not expose a mobile capture claim. |
| Web | Capture runs on the server, not in the browser | Tenant-scoped authorization, explicit target and duration, server-side privilege boundary, and audit. |

A future capture service must require the interface and duration before starting, bound the capture size, redact payloads from logs, and treat captured traffic as sensitive data. The current crate deliberately has no `pcap` dependency or privileged helper.

## Compatibility boundaries

| Area | Boundary |
|---|---|
| Host monitoring | Linux `/proc` and `/sys`; macOS, Windows, and Android return `unsupported`. |
| Process memory | Resident pages assume 4096-byte pages; the field is an approximation on unusual page sizes. |
| Processes and ports | No command-line or socket-holder resolution in this increment. |
| Interfaces | Counters and link state only; addresses and routes are not exposed. |
| Services | systemd units only; SysV, OpenRC, launchd, and Windows services are later adapters. |
| Diagnostics | TCP connect only; no ICMP, UDP payload, TLS handshake, or arbitrary command execution. |
| Firewall | firewalld default zone and UFW simple rules; no rich rules, zones, sources, or Windows firewall. |
| Confirmation | The service enforces plan identity, expiry, and single use; it cannot prove that a human saw the dialog. The client owns that confirmation. |

## Verification

The workspace checks are the same as CI:

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
```

The focused suite is:

```sh
cargo test --locked -p termera-ops
```

The hosted matrix runs the focused suite on Linux, macOS, and Windows, and the workspace suite exercises the crate on all CI targets. Linux tests also sample the real `/proc` host and run the loopback diagnostics probe. Firewall tests use a recording `CommandRunner`; they never change a real firewall.

Acceptance evidence:

| Claim | Test |
|---|---|
| Sampling is rate-limited and returns the cache before the interval | `monitor::tests::sampling_is_rate_limited_and_sequences_increase` |
| The last consumer removes demand and the cached snapshot | `monitor::tests::the_last_consumer_stops_sampling_and_clears_the_cache` |
| Shutdown refuses new watches and cancels existing samples | `monitor::tests::owners_are_isolated_and_shutdown_refuses_work` |
| Large process and port lists are bounded | `monitor::linux::tests::the_linux_source_samples_the_running_host` and `tests/host_monitor.rs` |
| Unsupported platforms are capability-gated | `tests/host_monitor.rs::unsupported_platforms_report_unsupported` |
| Unauthorized diagnostics never resolve or connect | `diagnostics::tests::only_authorized_targets_reach_the_probe` and `tests/diagnostics.rs` |
| Foreign owners cannot use another scope | `diagnostics::tests::a_foreign_owner_cannot_use_an_authorized_scope` |
| Cancellation and deadlines stop before I/O | `diagnostics::tests::cancellation_and_expired_deadlines_stop_before_the_probe` |
| Firewall preview runs no commands and shows exact argv | `firewall::tests::firewalld_preview_is_exact_and_runs_nothing` |
| A plan is owner- and instance-bound and single-use | `firewall::tests::a_plan_is_bound_to_its_owner`, `a_plan_from_another_instance_is_rejected`, `firewalld_apply_runs_the_previewed_commands_once` |
| Expiry and replay are refused | `firewall::tests::expired_plans_are_refused_without_running_commands` |
| Permission and partial failures are mapped and audited | `firewall::tests::permission_and_partial_failures_are_reported_and_audited` |
| firewalld deny is refused before a plan | `firewall::tests::firewalld_deny_is_unsupported_before_a_plan_exists` |
| Workspace dependency boundaries include the crate | `python3 -B tools/check_workspace.py` |

Hosted evidence for this increment:

| Workflow | Run | Result |
|---|---|---|
| Host operations | [48036557605](https://github.com/sagehou/termera/actions/runs/48036557605) | Linux contracts, Clippy, and the real-host sample passed. Windows and macOS compatibility jobs passed. |
| Rust CI | [48036557765](https://github.com/sagehou/termera/actions/runs/48036557765) | Workspace formatting, check, Clippy, and tests passed on Linux, macOS, and Windows. |

## Next increments

P24E prioritizes a Windows host overview and bounded watch lifecycle. macOS-specific adapters and privileged tools do not gate this release. [P24 delivery order](EXECUTION_ORDER.md#p24-delivery-order)

1. Route monitoring, diagnostics, and firewall plans through `termera-native::Application` and the Web v1 service, including the confirmation dialog.
2. Add native macOS, Windows, and server host adapters behind the existing platform reports.
3. Add packet capture with the privilege, duration, and platform rules above.
4. Add SSH-based remote diagnostics and firewall operations through the P11 transport.
5. Add notes, command history, quick commands, and local temporary services.
