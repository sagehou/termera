# Shared Rust service contract

## Workspace

Domain and core use the Rust standard library. The native client calls `termera-native::Application` in-process. The `termera-server::v1::Service` adapter maps requests and responses over the same `termera-core::Application`. [P07 / #5](https://github.com/sagehou/termera/issues/5)

| Crate | P07 boundary |
|---|---|
| `termera-domain` | Typed identifiers, connection profiles, capabilities, ownership, locale override, error codes and session events. |
| `termera-core` | Save and list profiles, read and write the locale override, and start a session through injected store and provider traits. |
| `termera-session` | Application-owned session manager, transport cancellation, bounded streams and event sequencing. |
| `termera-files` | Rooted file-provider adapters. [File provider contract](FILES.md) |
| `termera-databases` | Database provider and connection contracts, checked parameter binding, bounded row streams, SQL adapters for SQLite, PostgreSQL/CockroachDB, MySQL/MariaDB/TiDB and rqlite, native-command adapters for Redis, MongoDB and Elasticsearch, and UI-independent workbench services. [Database providers](DATABASES.md) |
| `termera-containers` | Container and orchestrator provider contracts, validated endpoint and kubeconfig profiles, bounded log and exec streams, container inspection, and plan/consent/audit mutations. [Container providers](CONTAINERS.md) |
| `termera-ops` | Host monitoring with explicit consumer demand, owner-authorized connectivity diagnostics, and firewalld/UFW confirmation plans with exact commands and a bounded audit log. [Host operations](OPERATIONS.md) |
| `termera-ai` | OpenAI-compatible and Anthropic-compatible streaming providers, a schema-validated tool registry, command and SQL risk classification, approval modes with single-use consent, the bounded agent loop, Skills, prompts, and an MCP client and server. [AI integration](AI.md) |
| `termera-settings` | Validated, versioned appearance, terminal palette, background and keybinding settings with safe migration. [Settings contract](SETTINGS.md) |
| `termera-sync` | Encrypted append-only configuration revisions, deterministic conflict reporting, a resumable journal and Git/WebDAV/SFTP/S3 transports. [Sync contract](SYNC.md) |
| `termera-remote` | UI-independent VNC and RDP providers, a blocked SPICE provider boundary, bounded/coalescing frames, and input commands. X11 forwarding lives in the SSH transport. [Remote desktop](REMOTE_DESKTOP.md) |
| `termera-native`, `termera-server` | In-process service API, the v1 transport mapping, and the owner-scoped assistant composition (`termera-server::assistant::Assistant`). |
| `termera-test-fixtures` | In-memory store and protocol provider, with tests for both client paths. |
| `termera-terminal`, `termera-storage`, `termera-security`, `termera-protocols` | Crate boundaries for the terminal, persistence, secret store and protocol implementations. |

The dependency check inspects Cargo's declared and resolved graph. It rejects reverse dependencies, production use of fixture crates, and UI or terminal-engine dependencies in the protected core graph. The session crate uses Tokio. [Architecture](ARCHITECTURE.md#dependency-direction) · [Session runtime](SESSION_RUNTIME.md)

## Ownership and operation lifetime

- Every call receives a `RequestContext` with an owner, a monotonic deadline and a cancellation check. The caller constructs the owner from its local account or authenticated server identity. Web parameters carry resource IDs. Authentication and the HTTP/WebSocket transport belong to P13. [P13 / #23](https://github.com/sagehou/termera/issues/23)
- Stores scope every access by both tenant and user. A foreign resource lookup returns `not_found`. A profile stores only a credential reference. The vault resolves that reference within the caller's scope.
- The service checks the request before dispatch and after reading the selected profile. Adapters check again before starting I/O or committing changes and make in-flight I/O cancellable with their runtime. A successful write or session start returns its committed result. The session's shutdown and reconnect policy owns its lifetime after creation. [P08 / #6](https://github.com/sagehou/termera/issues/6)
- An explicit locale override preserves the supplied language tag. The default preference carries no tag. P10A owns canonicalization, resolution and translation resources. [P10A / #24](https://github.com/sagehou/termera/issues/24)
- Database queries use the same request scope. `termera-databases` binds a connection to its request owner, requires a `QueryControl` for in-flight cancellation, and delivers bounded `RowPage`s. Credentials are resolved only through the owner-scoped secret store. [Database providers](DATABASES.md)
- Container and cluster calls use the same request scope. `termera-containers` binds a connection to its request owner and reports the `ConnectionId` of the profile it was opened from. Every mutation needs an `ActionPlan` and a `Consent` for that exact plan on that connection, and every attempt is recorded in a bounded audit log. Logs and exec use a caller-owned `StreamControl` for cancellation. A read-only profile advertises only read operations and refuses exec. [Container providers](CONTAINERS.md)
- Host operations use the request owner. A monitoring cache and sequence belong to one owner and are removed when the last watch drops; diagnostics only accept target IDs explicitly authorized for the owner; and a firewall `FirewallPlan` is bound to its owner, service instance, command signature, and expiry and is consumed before the first command runs. [Host operations](OPERATIONS.md)
- Desktop AI credentials use a distinct service namespace through OsVault::model_gateway. A load revalidates the entire record before installing a provider. The key never enters the server API, profile database or portable export.
- AI calls use the owner from the request scope, which outlives a borrowed `RequestContext`. A conversation, its context items, tool plans and consents are owner-scoped. A tool call is refused unless its target is inside the granted session or workspace scope, and a destructive call is confirmed before execution. MCP servers verify the connection credential and expose only granted tools. [AI integration](AI.md)
- Settings reads and writes use the request owner. The stored document is bounded to 64 KiB and validated before replacement. Sync exports and replaces the same owner-scoped archive; it encrypts every revision with the sync passphrase, never exports credential references, and reports a same-value conflict instead of silently overwriting it. A failed or interrupted sync resumes from the encrypted journal. [Settings contract](SETTINGS.md) · [Sync contract](SYNC.md)
- Remote-desktop providers own their transport and frame decoding, publish one bounded pending frame, and require an explicit certificate policy for RDP. The view consumes owned RGB frames and maps input through the same provider-independent command type. X11 forwarding is an SSH session capability with a local-display bridge. [Remote desktop](REMOTE_DESKTOP.md)

## Web API v1 mapping

`termera-server::v1` defines request, response and event values for the `/api/v1` proof. The native caller shares the domain behavior and reads Rust types directly. [HTTP and WebSocket proof](evidence/m0/web/README.md)

| Operation | v1 contract |
|---|---|
| List connections | Return `id`, `name`, `protocol` and the available `capabilities` for the caller. |
| Open session | Accept `connection_id` and `capability`. Return `id`, `connection_id`, `capability` and `state`. |
| Session state event | Return `kind` (`session.state_changed`), `session_id`, `sequence` and `state` to the event owner. |
| Failure | Return a stable `code` string such as `not_found`, `unsupported`, `cancelled` or `deadline_exceeded`. |

Identifiers use 32 lowercase hexadecimal digits and sequence numbers use decimal strings. Session state contains a stable `name` and an optional `error` with a code. Sequence numbers start at one and increase within a session. Web connection responses expose display metadata and omit credential references, login names and network addresses.

`termera-server::v1::Service::with_assistant` adds the owner-scoped assistant operations. A run is identified by a decimal string, and its events carry a decimal sequence, a stable kind (`text`, `approval`, `usage`, `completed` or `failed`), optional text, an optional plan with tool, target, risk and a redacted preview, and an optional error code. A decision names the plan and approves or denies it with an optional bounded reason. Every operation checks the authenticated owner and a foreign conversation, run or plan returns `not_found`.

Keep v1 field names, types and meanings stable. New optional fields can be added compatibly. A breaking change uses a new major path and event contract. The adapter keeps schema changes at the transport boundary.

## Verify

```sh
cargo test --workspace --locked
python3 -B -m unittest discover -s tools -p 'test_*.py'
python3 -B tools/check_workspace.py
```

The integration tests pass native and v1 requests to the same application instance. They exercise ownership, credential-reference handling, capability selection, deadline and cancellation, preference reset, and lossless event identifiers and sequences. CI also runs on Windows x64 and macOS ARM64 and checks Android ARM64 compilation.

## Docker Web workstation routes

The production auth response advertises `x-termera-workstation: 1`. All routes below use the authenticated owner under `/api/v1`. Never accept a caller-supplied tenant. [Deployment and permissions](WEB_SERVICE.md)

| Request | Contract |
|---|---|
| GET /workstation | Instance, account, role, scoped SSH profiles with pins, and administrable users. No secret bytes or vault handles. |
| POST /access | Tenant administrator supplies user ID and role (manage, use or disabled). |
| POST /profiles | Save with action save, optional personal id, approved source ID and name. Delete with action delete and personal id. No endpoint overrides. |
| GET /sessions | Discover the authenticated owner's attachable sessions. Reauthenticate and attach explicitly via the session stream. |
| POST /files/{profile}/{ticket} | A JSON line under 4096 bytes with action and path components, then raw bytes if applicable. Browser requests include an endpoint precondition (host, port and username). New editor actions require it. `save_copy` carries draft bytes and `replace` carries `original_size` original bytes followed by the draft. Both require a lowercase SHA-256 `digest` of the draft. [Limits and actions](FILES.md#docker-web-sftp) |
| DELETE /transfers/{ticket} | Cancel an active operation by its owner-scoped 32-hex ticket. |

WebSocket binary input carries raw terminal bytes. A text frame of the form `{"kind":"terminal.resize","columns":100,"rows":30}` shares the bounded input queue with keystrokes. The session manager validates columns 1–400 and rows 1–200. Server output preserves the binary generation envelope. P24E and P24F should reuse the same owner, revocation and audit boundaries when exposing their own capabilities.

## Local monitoring

The Windows terminal build requests an owner-scoped [MonitorWatch](OPERATIONS.md#windows-overview) from `termera-ops` only while monitoring is open. `SummaryOnly` limits the valid fields to total CPU utilization, physical memory and interface counters. This desktop service exposes no browser route. Stopping clears the chart and cancels the producer. A late Windows API result cannot populate a subsequent watch.

### SSH chat model selection

The bound conversations endpoint adds an ordered models array alongside the existing model field. A bound run accepts an optional model string. Omitting it selects the default. The server validates the ID against the current owner’s configuration and requires an attached SSH lease with the original state sequence. Unknown model IDs and secret-bearing prompts return invalid_input before opening the provider transport. The browser never supplies a credential or provider URL. [Chat contract](AI.md#web-ssh-chat)
