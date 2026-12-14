# Container and Kubernetes providers

`termera-containers` is the UI-independent infrastructure framework for P17 [#15](https://github.com/sagehou/termera/issues/15). It implements the provider contract, validated connection profiles, bounded log and exec streams, operator-confirmed mutations with an audit history, a Docker-compatible Engine API adapter used by the Docker and Podman providers, and a Kubernetes adapter with kubeconfig-based cluster access.

The crate depends on `termera-domain` for request scope and stable errors and on `termera-security` for opaque credential references. It does not depend on Slint, Svelte, or a terminal engine.

## Provider contract

| Type | Responsibility |
|---|---|
| `ContainerProvider` | Reports an engine and the operations it implements, then opens a `ContainerConnection` for one `ContainerProfile`. |
| `ContainerConnection` | Owns one runtime or cluster session and reports the `ConnectionId` of its profile. Every call is scoped to the owner from the successful `connect`. `close` makes later calls return `unavailable`. |
| `ContainerProviders` | Explicit engine-to-provider registry. A duplicate engine is a conflict; an unregistered engine is unsupported. |
| `ContainerProfile` | Validated routing metadata: identifier, display name, engine, endpoint, access policy, optional TLS trust and client identity. |
| `Operation` / `OperationSet` | The unit of work and the capability view. A caller must not offer an operation that is absent. |
| `ResourceRef` | A validated reference to a container, image, network, namespace, pod, deployment, or service. |
| `ContainerDetail` | The inspected configuration and state of one container: identity, image, state, timestamps, exit code, restart count, bounded command vector, and labels. |
| `Action` / `ActionPlan` / `Consent` | A mutation, the operating preview captured before it runs, and the operator's approval of that exact plan. |
| `AuditLog` | A bounded, owner-scoped, in-memory history of applied and failed actions. |
| `LogStream` / `ExecSession` | Bounded, cancellable log and interactive streams. |

Every call receives `RequestContext` (owner, monotonic deadline, cancellation predicate). Log and exec calls also receive a caller-owned `StreamControl`, so a view can stop a stream without dropping the connection. Each request checks the deadline and cancellation while it waits for the socket.

The registry is explicit rather than automatic. `ContainerProviders::engines` is what a workbench may display; an engine without a registered provider is `unsupported`.

`DockerProvider::new()` reports Docker, `DockerProvider::podman()` and `PodmanProvider::new()` report Podman, and `KubeProvider::new()` reports Kubernetes. All three can be registered together because each reports a distinct engine.

## Connection profiles and credentials

A profile stores routing metadata and, for mutual TLS, an opaque reference to a client key. It never stores a token or a key.

| Endpoint | Engines | Rules |
|---|---|---|
| `UnixSocket { path }` | Docker, Podman, containerd | Absolute path, no control characters. An SSH forward can expose a remote socket as a local path. |
| `Tcp { host, port, tls }` | Docker, Podman, containerd | Bare host and non-zero port. TLS defaults to `Required`; `Disabled` is explicit and never a fallback. |
| `Kubeconfig { path, context, namespace }` | Kubernetes | Absolute kubeconfig path with an optional pinned context and default namespace. The cluster address and credentials come from the file. |

- `with_tls_root` adds a certificate authority for a TLS-protected TCP endpoint. It is refused on a clear-text endpoint or on a cluster profile.
- `with_client_certificate(certificate, key)` stores the public certificate path and an opaque `SecretRef` for the private key. `resolve_credential` reads the key through the owner-scoped `termera-security::SecretStore`; the adapter receives it only for the connection attempt.
- `KubeconfigPolicy` controls cluster-file trust. The strict default requires the file to be inaccessible to group and others and refuses a cluster that disables certificate verification. `KubeconfigPolicy::permissive()` relaxes both, and each relaxation has its own flag.
- `AccessPolicy::ReadOnly` refuses every mutating operation and every interactive exec session before a request is sent, and the connection advertises only read operations so a viewer never offers an action it cannot perform. It is an accident-prevention boundary, not a sandbox: the daemon or cluster account's own permissions remain the security boundary.
- Debug output for profiles shows the credential reference, never secret bytes. Kubeconfig tokens and keys are held in `SecretBytes` and are never logged.

## Read, mutate, destructive

The operation set separates reads, plan-driven mutations, and interactive sessions:

| Class | Operations | Requirement |
|---|---|---|
| Read | `containers.list`, `containers.inspect`, `logs.stream`, `metrics.read`, `images.list`, `networks.list`, `namespaces.list`, `pods.list`, `deployments.list`, `services.list` | Any profile, including read-only. |
| Interactive | `exec.session` | A read-write profile. It takes no plan because the operator drives the session, but the process it starts can change the container. |
| Mutation | `containers.start`, `containers.stop`, `containers.restart`, `containers.remove`, `images.remove`, `pods.delete`, `deployments.restart`, `deployments.scale`, `deployments.delete`, `services.delete`, `namespaces.delete` | A plan and a matching consent. |
| Destructive mutation | `containers.remove`, `images.remove`, `pods.delete`, `deployments.delete`, `services.delete`, `namespaces.delete` | A plan and a matching consent, flagged as destructive. |

`Operation::is_read_only`, `Operation::mutates`, and `Operation::requires_write_access` express the split. A read-only profile narrows its advertised capabilities to the read set, so exec is absent and the call is refused with `permission_denied` before any request.

A mutation can only run through two calls:

1. `plan` reads the current object and returns an `ActionPlan` with a preview such as `container web-1 is running` or `deployment default/web uid 5f1c… generation 4 replicas 2`. A read-only profile refuses the plan with `permission_denied`, before any request.
2. `apply` requires a `Consent` for that exact plan on that exact connection. The consent token covers the connection identifier, engine, operation, target, and preview, so approving one plan cannot authorize another action, a changed preview, or the same action on a second connection. `apply` also re-reads the object and returns `source_changed` when the preview no longer describes it.

Every `apply` attempt is recorded in the connection's bounded `AuditLog`, including the ones refused before dispatch: a foreign plan or mismatched consent (`invalid_input`), a stale preview (`source_changed`), a missing object (`not_found`), and a dispatched failure. Audit entries contain no payloads and no credentials, and the log is never persisted or logged.

## Capability matrix

| Engine | State | Notes |
|---|---|---|
| Docker | in-progress | Engine API over a Unix socket or TLS-protected TCP. Container, image, and network listings, container inspection, statistics, bounded logs, interactive exec, start/stop/restart/remove with confirmation. Version negotiation requires API 1.24 or newer and addresses at most 1.41. |
| Podman | in-progress | The same Engine API contract through `podman system service`, registered as its own engine identity. It shares Docker's API version window (1.24–1.41) because both answer the documented Engine API; only the engine reported to the workbench differs. |
| Kubernetes | in-progress | kubeconfig contexts, namespaces, pods, deployments, services, bounded logs, exec over `v5.channel.k8s.io`, pod metrics when the metrics API is installed, and confirmed restart/scale/delete actions. |
| containerd / nerdctl | validating | containerd's API is gRPC with its own namespace and content-store model; an adapter needs generated protobuf clients, a per-OS socket model, and fixtures against a real containerd. No provider is registered. |
| WSLC | validating | WSLC is a Windows-local container service reached through a Windows named pipe. The profile model has no secure way to express that transport yet, so a WSLC profile is refused with `unsupported` rather than approximated by a Unix socket. |

Advertised operations mean the adapter implements a usable behavior:

| Operation | Docker | Podman | Kubernetes |
|---|:---:|:---:|:---:|
| Container listing and inspection | yes | yes | no (pods are the unit) |
| Image and network listing | yes | yes | no |
| Container logs | yes | yes | no |
| Container exec | yes | yes | no |
| Namespace listing | no | no | yes |
| Pod, deployment, service listing | no | no | yes |
| Metrics | container statistics | container statistics | pod metrics (metrics API) |
| Container lifecycle | yes | yes | no |
| Workload mutations | images.remove | images.remove | restart, scale, delete |

Pod logs and pod exec exist on the Kubernetes connection under the same `logs.stream` and `exec.session` operations; a pod target with a container selector is the cluster equivalent of a container target. A runtime connection refuses a container selector because the container is already the target. Kubernetes does not implement `containers.inspect`, so it does not advertise that operation.

Exec is a write-capable interactive session: a read-only profile does not advertise `exec.session` and refuses it with `permission_denied`. The operator decides whether to offer exec on a read-write connection; the adapter does not sandbox the command, because the container's own privileges are the boundary.

## Docker and Podman behavior

### Transport and versions

- The adapter speaks HTTP/1.1 to `GET /version`, then addresses the daemon through the negotiated version prefix. A daemon that advertises less than 1.24 is refused with `unsupported`; a newer one is addressed at 1.41, which covers every endpoint used here.
- One request uses one connection. Redirects, proxies, and content coding are never used, and every response body is bounded.
- Unix sockets and TCP are supported. TCP without TLS must be chosen explicitly. With TLS, public roots plus an optional profile CA are used, and a client certificate is presented when the profile carries one.

### Listings and statistics

- `GET /containers/json?all=1` becomes name-sorted `ContainerSummary` values with id, name, image, state, status, creation time, at most 64 labels, and at most 64 port mappings.
- `GET /containers/{id}/json` becomes one `ContainerDetail`: identity, name, image, state, created/started/finished timestamps, exit code, restart count, at most 64 command arguments, and at most 64 labels. Docker's zero timestamp (`0001-01-01T00:00:00Z`) is reported as absent rather than as a date.
- `GET /images/json` and `GET /networks` become sorted `ImageSummary` and `NetworkSummary` values. Every listing refuses more than 2,000 items with `resource_exhausted` instead of returning an unbounded page.
- `GET /containers/{id}/stats?stream=0` becomes one `ResourceMetrics` sample. CPU millicores use the daemon's usage and system deltas with the online CPU count; a zero system delta yields no CPU value rather than a fabricated one. Memory is `memory_stats.usage`, network totals are summed over the reported interfaces, and the process count is `pids_stats.current`.

### Logs

- `GET /containers/{id}/logs` always requests timestamps and asks for at most `tail` lines. `follow` is the caller's choice and is bounded by the same stream.
- `LogOptions::since` is an absolute Unix timestamp. Docker accepts RFC 3339 or a relative duration, so the adapter sends RFC 3339 (`since=2024-01-02T03:04:05Z`).
- A non-TTY stream carries 8-byte multiplexed frames (stream type, padding, big-endian length); a TTY stream is raw. The response `Content-Type` selects the decoder, and a partial frame at the end of the stream is a protocol error rather than a lost line.
- Lines are split across arbitrary read boundaries, an unterminated final line is delivered at the end, and CRLF is normalized. A line longer than 64 KiB reports `resource_exhausted`; lines are never truncated.

### Exec

- `POST /containers/{id}/exec` creates the process with `AttachStdout`, `AttachStderr`, the caller's `AttachStdin` and `Tty`, and the argument vector. The command is never shell-split.
- `POST /exec/{id}/start` is sent with `Upgrade: tcp`; the adapter requires the `101` upgrade and then owns the raw stream. stdout and stderr arrive as multiplexed frames unless the session is a TTY.
- stdin is queued behind a bounded channel and written by the same worker; closing stdin half-closes the transport. When the stream ends, the worker reads `GET /exec/{id}/json` until the process reports that it is no longer running and returns the exit code.

### Mutations

- `containers.start`, `containers.stop?t=`, `containers.restart?t=`, `containers.remove?force=&v=0`, and `images.remove?force=&noprune=0` are the only mutating requests. A `304` from start or stop means the container was already in that state and maps to `conflict`.
- The preview reads `GET /containers/{id}/json` (name and state) or `GET /images/{name}/json` (id), so a plan reflects the object at the time the operator saw it.

### Error mapping

| Docker condition | Domain error |
|---|---|
| Invalid parameter or malformed request | `invalid_input` |
| Unauthorized | `authentication_failed` |
| Forbidden | `permission_denied` |
| No such container, image, or network | `not_found` |
| Already started, already stopped, name conflict | `conflict` |
| Method or endpoint not implemented | `unsupported` |
| Too many requests, payload too large, no space | `resource_exhausted` |
| Daemon unavailable, connection failure | `unavailable` |
| Negotiated API too old | `unsupported` |

## Kubernetes behavior

### kubeconfig and contexts

- The loader bounds the file at 1 MiB, requires a regular file, and enforces the profile's private-file policy on Unix (`group`/`other` permission bits must be clear).
- `apiVersion: v1` and `kind: Config` are required. The selected context is the profile's context or `current-context`; its cluster and user must exist in the file, otherwise the result is `not_found`.
- Cluster trust: `certificate-authority-data` or `certificate-authority` (a path relative to the kubeconfig, or absolute), plus `tls-server-name`. A cluster with `insecure-skip-tls-verify: true` is refused unless the profile policy allows it; when it does, the transport accepts the server certificate but still verifies handshake signatures with the ring provider.
- User credentials: a bearer `token` or `tokenFile`, or a client certificate and key from `*-data` or file paths. `exec`, `auth-provider`, `username`, and the deprecated basic-auth secret field are refused with `unsupported`, because this adapter does not run credential plugins.
- A plain `http://` server is refused unless the policy allows an insecure server. The server may carry a path prefix for a proxied API.
- Tokens and keys are held in `SecretBytes`; the resolved context's `Debug` output shows lengths, never contents.

### Reads

- `namespaces`, `pods(namespace)`, `deployments(namespace)`, and `services(namespace)` map list items to bounded summaries. An empty namespace selects the profile's default. Names are validated as DNS labels or subdomains before they are percent-encoded into a request path.
- Pod summaries carry the phase, node, container names, restart counts, and creation time. Deployment summaries carry desired, ready, and available replicas plus the first container image. Service summaries carry the type, cluster IP, and ports.
- `metrics` reads `metrics.k8s.io/v1beta1` for one pod and sums container usage. CPU and memory quantities are parsed from their units (`n`, `u`, `m`, `Ki`, `Mi`, `Gi`, `K`, `M`, `G`, …); a cluster without the metrics API returns `not_found`, which the caller must present as "metrics unavailable" rather than zero usage.

### Logs

- `GET /api/v1/namespaces/{ns}/pods/{name}/log` requests timestamps, `tailLines`, and `follow`. The container is the caller's selection or the pod's only container; a multi-container pod without a selection is `invalid_input`.
- `LogOptions::since` is an absolute Unix timestamp; Kubernetes takes `sinceSeconds`, so the adapter converts it to the elapsed seconds at the request (a future timestamp becomes the smallest positive window of one second).
- The body is a plain text stream, decoded with the same line, batch, and cancellation rules as the runtime adapters.

### Exec

- The session uses `POST /api/v1/namespaces/{ns}/pods/{name}/exec` upgraded to the `v5.channel.k8s.io` WebSocket subprotocol, with repeated `command=` parameters.
- Channel 0 is stdin, 1 stdout, 2 stderr, 3 the error/status stream, and 4 a terminal resize. The status stream carries a Kubernetes `Status`; an `ExitCode` cause becomes the process exit code and `NonZeroExitCode` without a cause is reported as 1.
- The handshake verifies `Sec-WebSocket-Accept`; client frames are masked with fresh random keys; a ping is answered, and closing stdin sends the close frame, which ends the session as `kubectl` does.

### Mutations

| Action | Request |
|---|---|
| `pods.delete` | `DELETE …/pods/{name}` with an optional `gracePeriodSeconds` body |
| `deployments.restart` | `PATCH …/deployments/{name}` (strategic merge) with a `kubectl.kubernetes.io/restartedAt` annotation |
| `deployments.scale` | `PATCH …/deployments/{name}/scale` (merge patch) with `spec.replicas` |
| `deployments.delete`, `services.delete` | `DELETE` with `propagationPolicy=Background` |
| `namespaces.delete` | `DELETE /api/v1/namespaces/{name}` |

Each plan preview includes the object's UID and generation (or phase), so a deleted-and-recreated object with the same name produces a different preview and the earlier consent is refused with `source_changed`.

### Error mapping

The response `Status` reason selects the domain error: `NotFound`, `Forbidden`, `Unauthorized`, `Conflict`/`AlreadyExists`, `Invalid`/`BadRequest`, `Timeout`/`ServerTimeout`, `TooManyRequests`, and `ServiceUnavailable`/`InternalError`. A response without a recognizable reason falls back to the HTTP status.

## Stream and buffer bounds

| Resource | Bound and behavior |
|---|---|
| Log line | 64 KiB. A longer line reports `resource_exhausted`; it is never truncated. |
| Log batch | 256 lines and 1 MiB. |
| Queued batches | Four per stream; a slow consumer applies backpressure. |
| Log tail | 10,000 lines per request. |
| Log timestamps | The adapters request them and split an RFC 3339 prefix into Unix seconds. |
| Exec arguments | 64 arguments, 4 KiB each, 32 KiB total. |
| Exec stdin chunk | 64 KiB; eight queued chunks before the writer waits. |
| Exec output chunk | 16 KiB reads; eight queued chunks before the reader waits. |
| Multiplexed frame | 1 MiB. An incomplete trailing frame is a protocol error. |
| WebSocket message | 1 MiB. |
| HTTP response body | 16 MiB for JSON, 16 KiB per read for streams; headers are limited to 16 KiB and 64 fields. |
| Listing | 2,000 items per call. |
| Cancellation poll | 20 ms while a request or stream waits. |

Dropping a `LogStream` or `ExecSession` abandons it: the producer observes the abandonment at the next poll, drops the transport, and the session's worker is aborted.

## Security boundaries

- Container logs and exec are the daemon's authority, not a sandbox. An exec command runs with the container's privileges; a read-only profile still allows logs, exec, and metrics because they are reads of the connection, and the caller decides whether to offer exec.
- The runtime API socket is a root-equivalent endpoint on most hosts. Termera does not copy, persist, or log socket contents, but access to the socket is the operator's privilege.
- Kubeconfig files and tokens are secrets. The loader bounds them, checks file permissions, keeps secrets in zeroizing buffers, and never logs them. `exec` and `auth-provider` plugins are refused because they execute third-party code.
- Destructive actions always require a plan and a matching consent; a read-only profile refuses them before any request. The audit history records target and outcome, never payloads.
- SSH forwarding is an application concern: the profile accepts the local socket or forwarded TCP endpoint that the SSH layer exposes. The crate never opens or manages an SSH transport.

## Verification

The Containers workflow runs formatting, workspace-boundary checks, Clippy, and the full provider suite on every change. It also starts a real Docker daemon, a real Podman service, and a kind cluster, and runs the matching `--ignored` suite against each.

Hosted evidence for this increment:

- Container providers run [48021911631](https://github.com/sagehou/termera/actions/runs/48021911631): `contracts`, `docker`, `podman` and `kubernetes` jobs passed. The cluster job ran the full suite against kind v0.24.0 / Kubernetes v1.31.0, including logs, exec over `v5.channel.k8s.io`, and the confirmed restart/scale/delete actions.
- Rust CI run [48021911742](https://github.com/sagehou/termera/actions/runs/48021911742): the Linux, Windows and macOS workspace jobs passed, including `cargo check`, Clippy, the full workspace tests and the Android ARM64 check.
- Draft PR [#69](https://github.com/sagehou/termera/pull/69).

```sh
cargo fmt --all -- --check
cargo clippy --locked -p termera-containers --all-targets -- -D warnings
cargo test --locked -p termera-containers -- --test-threads=1
python3 -B tools/check_workspace.py
python3 -B -m unittest discover -s tools -p 'test_*.py'
```

The runtime suite is explicit because it needs a running daemon:

```sh
TERMERA_TEST_DOCKER_ENDPOINT=unix:///var/run/docker.sock \
TERMERA_TEST_DOCKER_CONTAINER=termera-fixture \
cargo test --locked -p termera-containers --test docker -- --ignored --test-threads=1
```

The same suite runs for Podman from `TERMERA_TEST_PODMAN_{ENDPOINT,CONTAINER}`. The cluster suite uses `TERMERA_TEST_KUBECONFIG`, `TERMERA_TEST_KUBERNETES_{CONTEXT,NAMESPACE,DEPLOYMENT}`.

| Acceptance area | Tests |
|---|---|
| Provider contract and registry | `the_registry_routes_by_engine_and_rejects_duplicates`, `capability_and_access_checks_precede_dispatch`, `operations_apply_to_the_matching_object_kinds` |
| Profiles and credentials | `runtime_profiles_require_a_socket_or_tcp_endpoint`, `tcp_profiles_default_to_tls_and_take_optional_trust`, `client_certificates_keep_the_key_as_a_reference`, `cluster_profiles_select_a_context_and_default_namespace`, `planned_engines_are_explicit_about_their_endpoint_model` |
| Read-only and mutating split | `a_read_only_profile_refuses_mutations_before_any_request` (Docker), `read_only_profiles_and_foreign_owners_are_refused` (Kubernetes), `read_only_profiles_and_missing_targets_fail_cleanly` (hosted), `read_only_profiles_and_missing_namespaces_fail_cleanly` (hosted) |
| Interactive exec policy | `a_read_only_profile_refuses_exec_before_any_request` (Docker), `a_read_only_profile_refuses_exec_and_inspection` (Kubernetes), `capability_and_access_checks_precede_dispatch` in the provider suite |
| Container inspection | `container_inspection_is_advertised_and_parsed`, `a_read_only_profile_refuses_exec_and_inspection` |
| Consent bound to one connection | `a_plan_is_bound_to_its_connection` (Docker and Kubernetes), `a_plan_token_covers_connection_engine_action_target_and_preview` |
| Log windows | `docker_since_is_sent_as_rfc3339`, `kubernetes_since_is_relative_seconds` |
| Destructive confirmation and audit | `plans_require_the_matching_consent_and_a_current_preview`, `a_stale_plan_is_refused_after_the_object_changes`, `destructive_actions_are_marked_and_recorded`, `the_audit_ring_is_bounded_and_keeps_the_newest_records`, `restarts_scale_and_deletes_require_a_matching_consent` |
| Bounded log streams | `lines_are_assembled_across_chunks_and_streams`, `oversized_lines_are_refused_instead_of_truncated`, `batches_are_bounded_by_line_count`, `batches_are_bounded_by_bytes`, `log_lines_are_delivered_in_bounded_batches` |
| Cancellation and deadlines | `cancellation_is_shared_and_stops_the_stream`, `cancelling_or_dropping_a_log_stream_releases_the_transport`, `cancellation_interrupts_a_silent_server`, `a_deadline_stops_the_wait`, `log_lines_are_timestamped_and_cancellable` |
| Bounded exec | `commands_are_validated_before_a_session_opens`, `input_is_echoed_in_bounded_chunks_and_the_exit_code_is_reported`, `client_messages_are_masked_and_bounded`, `exec_streams_frames_and_reports_the_exit_code`, `exec_runs_over_the_websocket_channel_protocol` |
| Framing and transport | `frames_are_reassembled_across_chunks`, `an_incomplete_frame_is_not_lost`, `malformed_and_oversized_frames_are_refused`, `chunked_responses_stream_in_order`, `an_upgrade_keeps_the_bytes_after_the_head`, `oversized_headers_and_bodies_are_bounded` |
| kubeconfig handling | `a_client_certificate_context_resolves_with_its_namespace`, `the_trust_policy_gates_insecure_clusters`, `unsupported_credentials_and_oversized_files_are_refused`, `a_group_readable_kubeconfig_is_refused_by_the_private_file_policy`, `relative_certificate_paths_resolve_against_the_kubeconfig_directory`, `server_addresses_are_parsed_strictly` |
| YAML subset | `a_kubeconfig_shaped_document_is_decoded`, `unsupported_constructs_are_refused_rather_than_guessed`, `malformed_documents_are_rejected` |
| Resource parsing | `the_provider_lists_containers_with_a_negotiated_version`, `container_statistics_become_one_bounded_sample`, `cluster_resources_are_listed_in_a_stable_order`, `pod_metrics_use_the_metrics_api_and_are_not_approximated`, `quantities_use_their_declared_units` |
| API errors | `statuses_map_onto_the_stable_taxonomy`, `api_errors_map_to_the_stable_taxonomy`, `unsupported_operations_and_bad_targets_are_refused` |
| Hosted lifecycle | `engines_list_containers_images_and_networks`, `logs_exec_and_metrics_cover_the_fixture_container`, `lifecycle_actions_are_confirmed_and_audited`, `cluster_lists_namespaces_and_workloads`, `logs_exec_and_metrics_cover_the_fixture_pod`, `deployment_mutations_are_confirmed_and_audited`, `deleting_a_pod_is_destructive_and_audited` |

The hosted matrix is:

| Job | Fixture |
|---|---|
| `contracts` | No daemon. Formatting, boundaries, Clippy, unit and fixture suites. |
| `docker` | The runner's Docker daemon and a `busybox` fixture container. |
| `podman` | `podman system service` and the same fixture container. |
| `kubernetes` | kind v0.24.0 with Kubernetes v1.31.0 and a two-replica `busybox` deployment. |

A hosted result is the acceptance evidence for an engine. A run without a daemon proves only the contract and the scripted fixtures.

## Compatibility boundaries

| Area | Boundary |
|---|---|
| Docker | Engine API 1.24–1.41. Newer daemons are addressed at 1.41. Windows named pipes (npipe) are not implemented. |
| Podman | The Docker-compatible API served by `podman system service`. Podman-specific libpod endpoints are not used. |
| Kubernetes | The v1 core API, `apps/v1`, and `metrics.k8s.io/v1beta1`. Server-side apply, watch streams, events, and CustomResourceDefinitions are later increments. |
| kubeconfig | Credential plugins, proxies, and basic authentication are refused. Client certificates and bearer tokens are supported. |
| Exec | One attached process per session. Terminal resize is defined by the protocol but no resize call is exposed yet. |
| Images | Listing and removal only. Pull, build, tag, and push are not part of this increment. |
| SSH | Remote daemons are reached through an application-level forward; the crate does not own the SSH transport. |

## Providers that are not implemented

| Engine | State | Required independent evidence |
|---|---|---|
| containerd / nerdctl | validating | Generated containerd gRPC clients, namespace and content-store handling, image and task lifecycle, a per-OS socket fixture, and hosted end-to-end evidence. |
| WSLC | validating | The Windows named-pipe transport, the WSLC service contract, Windows hosted fixtures, and a profile model that can express the endpoint securely. |

Neither engine is registered in `ContainerProviders`, and a profile for WSLC is refused at construction.

## Next increments

P24E prioritizes Docker Engine over TLS and Kubernetes on Windows and Web. Prove namespace and target selection, stream shutdown and mutation consent through each client. Podman UI can follow. [P24 delivery order](EXECUTION_ORDER.md#p24-delivery-order)

1. Route saved infrastructure profiles and container operations through the shared application boundary.
2. Add the native and Web container views that consume listings, logs, exec, metrics, and confirmation dialogs.
3. Add image pull, container create, and network mutations with the same plan/consent contract.
4. Add watch-based resource updates and Kubernetes events.
5. Add the containerd and WSLC adapters behind their own capability matrices and hosted fixtures.
