# Architecture

## Overview

Termera is a Rust workspace with a UI-independent core, native clients, and a separate Web client.

```text
Desktop / Android (Slint)             Docker Web (Svelte)
          |                                  |
          | native application API          | HTTP / WebSocket
          +------------------+---------------+
                             |
                      Rust application layer
                             |
        +--------------------+--------------------+
        |                    |                    |
   Session runtime       Domain services      Persistence
        |                    |                    |
  Protocol adapters    AI / MCP / Ops       SQLite / secrets
        |
  SSH / SFTP / DB / containers / K8s / RDP / VNC / ...
```

## Workspace boundaries

- `termera-domain`: domain types, IDs, errors, capability traits, policy types.
- `termera-i18n`: language matching, shared catalogs and locale-aware message formatting.
- `termera-core`: application services and orchestration; no UI dependency.
- `termera-session`: session lifecycle, reconnect, cancellation, output flow control.
- `termera-files`: rooted file-provider adapters and bounded directory enumeration.
- `termera-databases`: database provider contracts, validated connection profiles, credential references, bounded query streams, SQL adapters for SQLite, PostgreSQL/CockroachDB, MySQL/MariaDB/TiDB and rqlite, native-command adapters for Redis, MongoDB and Elasticsearch, and UI-independent workbench services for schema navigation, result grids, query history, transactions, safe row editing and CSV/JSON transfer.
- `termera-containers`: container and orchestrator provider contracts, validated endpoint and kubeconfig profiles, a Docker-compatible Engine API adapter for Docker and Podman, a Kubernetes adapter with kubeconfig contexts, bounded log and exec streams, resource listings and metrics, and operator-confirmed mutations with an audit history.
- `termera-ops`: bounded host monitoring with explicit consumer demand, authorized connectivity diagnostics, and firewalld/UFW confirmation plans with exact commands and an audit history.
- `termera-remote`: UI-independent VNC and RDP providers, a blocked SPICE boundary, bounded frame/input flow, and platform capability records. X11 forwarding is part of the SSH transport.
- `termera-terminal`: terminal state adapter, input encoding, rendering model, scrollback policies.
- `termera-storage`: SQLite persistence, migrations, import/export, the versioned configuration archive, and three-way configuration merge.
- `termera-settings`: versioned appearance, terminal palette, background and keybinding settings with migration.
- `termera-sync`: encrypted append-only configuration revisions, conflict resolution, a resumable journal and Git/WebDAV/SFTP/S3 transports.
- `termera-security`: secret references, key management, encryption, secure defaults.
- `termera-protocols`: protocol adapters grouped by capability.
- `termera-ai`: OpenAI-compatible and Anthropic-compatible providers with bounded streaming, a schema-validated tool registry with command and SQL risk classification, configurable approval modes with single-use consent, the bounded agent loop, owner-scoped Skills and prompts, and an MCP client and server over framed JSON-RPC.
- `termera-native`: Slint application and platform integration.
- `termera-server`: Web/API service, authentication, tenant boundaries, WebSocket streaming, and the owner-scoped assistant composition used by the v1 and Web entries.
- `termera-test-fixtures`: in-memory implementations and cross-client service tests.
- `web`: Svelte client.

The workspace may begin with fewer crates, but these dependency boundaries must remain clear.

## Dependency direction

- Domain types depend only on small foundational crates.
- Core depends on domain and capability traits, not UI frameworks.
- Protocol implementations implement domain capabilities.
- Database adapters implement the `termera-databases` provider and connection contracts without depending on a UI framework.
- Container adapters implement the `termera-containers` provider and connection contracts. A mutation is only reachable through an `ActionPlan` and a matching `Consent`, and every attempt is recorded in a bounded audit log.
- Host operations implement the `termera-ops` services. Monitoring is demand-gated and rate-limited, diagnostics accept only owner-authorized target IDs, and firewall mutations are previewed as exact commands and run at most once after confirmation.
- The server registers `termera-ai` through `termera-server::assistant::Assistant`: provider configuration stays server-side, conversations, runs, Skills and MCP clients are owner-scoped, and the v1 and Web entries expose the run, approval, cancellation and Skills operations. AI work uses `termera-ai::Provider` over an injected `ModelTransport`; a tool call reaches an executor only after the schema, grant, risk and approval checks, and every attempt is audited. The MCP server reuses the same dispatch path, verifies the credential presented by the transport, and cancels an in-flight request on `notifications/cancelled`.
- Settings are validated and migrated by `termera-settings`; `termera-storage` persists the bounded document and includes it in configuration archives. Sync credentials and passphrases never enter the document.
- `termera-sync` merges exported archives three ways, encrypts each revision with the owner's sync passphrase, and publishes only through an injected `RevisionStore`. It reuses the verified WebDAV, S3 and SFTP providers and a dedicated Git checkout; SMB stays capability-gated until #63.
- Remote-desktop providers own their transport and frame decoding, publish one bounded pending frame, and require an explicit certificate policy for RDP. The view consumes owned RGB frames and maps input through the same provider-independent command type. X11 forwarding is an SSH session capability with a local-display bridge. [Remote desktop](REMOTE_DESKTOP.md)
- Native and Web clients call application services.
- UI state never owns protocol sockets or long-running tasks.
- Persistence and secret storage are behind interfaces.

`termera-core` and `termera-session` each depend on `termera-domain`. The native and server crates consume the same application service. The workspace checks all Cargo features and target declarations in CI. [Shared service contract](CORE_API.md) · [Domain glossary](../GLOSSARY.md)

## Session lifecycle

A session is an application-level resource with an explicit state machine: created, connecting, active, reconnecting, closing, closed, failed. The session manager owns cancellation and shutdown. Views subscribe to bounded event streams and may detach without terminating the session.

The SSH adapter implements the session runtime connector and obtains scoped host trust and credentials through provider interfaces. [SSH provider](SSH.md)

Terminal output must use bounded queues and backpressure/coalescing. Terminal scrollback and mirror/context buffers have independent budgets.

The application injects `SessionManager` through the session provider contract. Consumers can detach, read a current snapshot and subscribe again. The manager owns the transport, retry budget and explicit shutdown. [Runtime contract and limits](SESSION_RUNTIME.md)

## Terminal engine

Use Ghostty `libghostty-vt` as the first candidate for terminal parsing and state. Wrap it behind a narrow, version-pinned adapter. Termera owns:

- Rendering cells and images through Slint.
- Keyboard, IME, mouse, selection, clipboard, and accessibility behavior.
- Scrollback budgeting and session mirroring.
- Search, hyperlinks, shell integration, recording, and AI context.
- Compatibility shims for terminal extensions.

Do not assume Ghostty's current feature set is identical to the reference terminal implementation. See the terminal validation issue.

## Desktop and mobile

Slint renders the native interface. Platform services provide secure credential storage, filesystem access, PTY, serial devices, notifications, global shortcuts, and packaging. Each service has a capability interface and platform adapter.

Remote desktop providers own their connections and frame decoding in the UI-independent `termera-remote` crate. The native client consumes owned RGB frames and coalesces pending frames before drawing them in Slint. The session receives input in remote framebuffer coordinates. VNC uses RFB, RDP uses a pure-Rust TLS/NLA stack, SPICE remains provider-blocked, and X11 forwarding uses an SSH session channel with a local-display bridge. [Remote desktop](REMOTE_DESKTOP.md) · [ADR-013](DECISIONS.md#adr-013-native-remote-desktop-frames-in-slint)

## Web

The Web client is a separate Svelte application. It communicates with the Rust service using authenticated HTTP APIs and WebSockets. The server is a first-class deployment mode, not a desktop UI embedded in a browser.

Tenant isolation, server-side secret handling, audit logs, and deployment hardening are mandatory before public multi-user deployment.

The Web service composes the shared SQLite store, encrypted vault and SSH connector with the versioned HTTP and WebSocket transport. Operator-issued token digests resolve to a tenant and user on the server. Web-only code is behind the server crate's `web-service` feature. [Web service deployment](WEB_SERVICE.md)

## Persistence and security

- SQLite schema migrations are versioned.
- Secret values are stored separately from connection metadata.
- Use OS credential stores on desktop/mobile when available.
- Web mode uses server-side secret protection and strict tenant isolation.
- Import/export is explicit, versioned, and supports encrypted bundles.
- Logs redact credentials and sensitive payloads by default.

P09 implements the SQLite store, secure credential adapters and portable metadata archives. The application passes an owner scope to every store call. The database holds credential references and the selected vault holds the secret bytes. [Persistence contract](PERSISTENCE.md)

## Platform capability boundaries

Platform APIs are abstracted behind explicit capabilities. The shared Rust core owns portable domain behavior, while platform adapters provide OS-specific secure storage, filesystem access, PTY, serial, notifications, shortcuts, and packaging. The Web deployment is server-backed: browser operations must not be described as local desktop capabilities. Consult [PLATFORM_CAPABILITIES.md](PLATFORM_CAPABILITIES.md) for the initial feature matrix.

## Internationalization

- Use BCP 47 tags as the canonical locale identifiers.
- A shared locale service resolves explicit user preference first, then native OS preferred languages or browser `navigator.languages`, then English.
- Matching is deterministic: exact locale, then language/script fallback, then English. For Chinese, distinguish Simplified (`zh-Hans`) and Traditional (`zh-Hant`) script variants; do not treat all `zh` variants as interchangeable.
- Persist the user's explicit locale override in application preferences. `System default` is represented as no override and is re-evaluated on startup.
- Runtime locale changes update all visible UI surfaces without restarting.
- Use one canonical translation source and reproducible generated/runtime adapters for Rust/Slint and Svelte/TypeScript. `locales/catalog.json` drives both the Rust build and the Web generation step. Translation resources must not be duplicated manually.
- Translation messages support interpolation, pluralization, translator comments, and locale-aware date/number formatting.
- Complete UI translations are English, Simplified Chinese, Traditional Chinese and Japanese. German, French, Spanish, Brazilian Portuguese, Russian and Korean cover the main surfaces and fall back per message; additional locales are added as data only.
- Protocol payloads, terminal output, remote errors, SQL content, paths, identifiers, and user-generated text are not translated.
- Pseudo-localization and missing-key checks are part of localization validation.

The clients reuse Fluent catalogs, with ICU4X formatting in Rust and `Intl` formatting in the browser. The stored locale override remains part of the domain preference contract. [Interface language contract](I18N.md)

## Observability

Structured logs, tracing spans, metrics for session state and queue pressure, and opt-in diagnostics. Do not collect terminal contents or credentials as telemetry.
