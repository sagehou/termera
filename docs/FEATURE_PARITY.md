# Feature parity matrix

## P24 integration audit

[Release priorities](PLATFORM_CAPABILITIES.md#p24-release-scope) · [Code, test and CI evidence](evidence/p24/README.md) · [Delivery order](EXECUTION_ORDER.md)

Stages describe separate evidence. **Architecture** defines a contract. **Core** implements shared behavior. **Provider** implements an adapter. **UI** means an exposed control or view, including previews. **Integration** connects that view to a real service for the named subset. **Verified** requires recorded target acceptance including failures and recovery. No row below is Verified at main 6f0fac8. A dash means no integrated workflow identified on main.

| Workflow | Shared implementation | Windows x64 | Docker Web | Android ARM64 |
|---|---|---|---|---|
| Profiles, trust and secrets | Core storage, vault and OS Provider | Integration for profile CRUD, SSH and Files trust, pinned-key review and removal, no complete credential editor | Integration for token login, tenant grants and CRUD using approved accounts | Profile editing, per-attempt password and owner-scoped host trust with fingerprint review and removal in the terminal APK |
| SSH, jump and tunnels | Provider with authentication, strict trust and forwarding | Integration for direct SSH, no forwarding UI | Integration for provisioned password SSH only | Direct SSH with a fresh prompt and in-place pane replacement after disconnect, physical device pending |
| VT, panes and recovery | Core session runtime and Ghostty adapter | Integration for live panes, [incremental text row updates](TERMINAL.md), selection, search and Activity reattach | Integration for browser VT, PTY resize, live session discovery and reattach | [Compact shell](NATIVE_SHELL.md#components) and Ghostty PTY with touch key banks, physical IME and recovery pending |
| Local PTY and WSL | Provider with platform PTY selection | Integration for PowerShell and CMD, WSL deferred | — | — |
| Local files | Provider and transfer queue | Integration for rooted desktop operations | — | Integration for scoped folders, listing, read-only preview and creation of new downloaded documents |
| Remote files | Providers per table below | Integration for SFTP, single-file SCP, read-only FTP/FTPS, WebDAV and S3 with provider limits | [SFTP integration](FILES.md#docker-web-sftp) up to 4 MiB, 64 KiB UTF-8 editing and checked saves, [directory filter and duplicate upload handling](WEB_SERVICE.md#workspace-controls) | [Password SFTP](FILES.md#android-scoped-browsing), paged browsing, preview and single-file transfers up to 4 MiB with destination refresh. Device acceptance pending |
| Database workbench | Core schema, grid, transactions and Providers | — | — | — |
| Docker, Podman and Kubernetes | Providers, bounded logs, exec and plans | — | — | — |
| Monitoring and diagnostics | Linux monitor and firewall Providers, Windows host counters, scoped diagnostics | [Activity overview](OPERATIONS.md#windows-overview) for local CPU, memory and network | — | — |
| AI, Skills and MCP | Core, Providers and assistant API | [Desktop chat dock](NATIVE_SHELL.md#desktop-ai-chat) for SSH-bound typed messages and a local OpenAI-compatible gateway or authenticated OpenAI/Anthropic HTTPS with optional OS credential storage. Real service and OS credential-store acceptance pending. Single-line shell suggestions can enter an editable session draft. Confirmed rebinding resets chat state. Editable, one-turn terminal excerpts require a matching live session. No command execution or tools. | SSH-bound text conversations, per-chat selection from 1–16 operator-configured models, target navigation and manual insertion of shell suggestions. Deployment coverage uses a controlled SSE endpoint. Real service, tools and approvals remain open. | — |
| RDP and VNC | Providers and optional frame adapter | Missing complete pane and trust workflow | — | — |
| Sync, archives, themes and keybindings | Core and sync Providers | [Terminal palette, font, cursor and new session history](SETTINGS.md#clients), language, UI theme and allowlisted diagnostics, no full sync or shortcut editor | Local theme, terminal palette, font, history and cursor shape and blink preferences | Live palette, font size, cursor and new session history in the terminal APK |
| Locale and legal | Core catalogs | Integration for shell settings and license | Integration for locale and license footer | Shell UI, device checks pending |

The detailed inventory retains component status. Read planned, validating, blocked, deferred and in-progress at the layer named in each note. A protocol test or signature check never promotes a client workflow.

## Platform support policy

Feature parity is not assumed across all platforms. See [PLATFORM_CAPABILITIES.md](PLATFORM_CAPABILITIES.md) for the capability-by-platform matrix and limitations. A platform feature is only marked verified after platform-specific acceptance tests pass.

The [workspace and interaction specification](PRODUCT_UX.md) defines how clients present targets, permissions and recovery actions.

[Slint native proof](evidence/m0/slint/README.md) tracks windowing, input and rendering evidence for the native client before production UI work.

## Platforms

| Capability | Target | Status |
|---|---|---|
| Windows x64 | Desktop | in-progress. The shell, workspace suite and window smoke pass on `windows-2025`; no installed-application or device check exists. [P23 evidence](evidence/p23/README.md#platform-build-coverage) |
| Windows ARM64 | Desktop | planned. No build or device result. |
| macOS Apple Silicon | Desktop | in-progress. Proof builds run on Apple Silicon; evaluation packages also build on Apple Silicon. Compatibility only. |
| macOS Intel | Desktop | in-progress. Shell tests and window smoke pass on `macos-15-intel`; no installed-application check. |
| Linux x64 | Desktop | in-progress. Shell tests and window smoke pass under Xvfb; no installed-application check. |
| Linux ARM64 | Desktop | planned. The proof builds run on `ubuntu-24.04-arm`; the shipping shell is not built for this target. |
| Android | Mobile | in-progress. ARM64 APK is built, debug-signed and verified, and an emulator Files smoke passes; no physical-device run. |
| Docker Web | Server + browser | in-progress. [Shared-core proof](evidence/m0/web/README.md) · [Web service](WEB_SERVICE.md) |
| iOS / HarmonyOS | Future evaluation | deferred |

## Terminal and sessions

P07 exercises saved profiles, capability discovery and session creation with in-memory providers. [Shared service contract](CORE_API.md)

| Feature | Status | Notes |
|---|---|---|
| SSH | in-progress | Password, private key, local agent and keyboard-interactive authentication with strict host-key verification. [Provider checks](SSH.md) |
| Telnet | planned | Legacy device support |
| Mosh | validating | UDP transport and roaming behavior |
| Raw TCP | planned | Raw byte stream |
| Serial | validating | Platform device access and configuration |
| Local shells | in-progress | PowerShell and CMD on Windows, bash on Unix. Physical desktop checks pending. |
| VT terminal state and input encoding | in-progress | The pinned Ghostty parser publishes a bounded viewport. Unchanged rows are shared across adjacent frames and Slint displays styled cells. [Terminal runtime](TERMINAL.md) |
| Inline terminal images | in-progress | Kitty RGB/RGBA placement and Slint composition are implemented. Sixel and iTerm2 image rendering remain deferred. [Terminal runtime](TERMINAL.md) |
| WSL | planned | Windows only |
| Workspace tabs and arbitrary split panes | in-progress | The Slint shell exercises nested layout, detachment and reattachment with live desktop sessions and deterministic smoke fixtures. [Native shell](NATIVE_SHELL.md). The session runtime verifies lifecycle under detached subscriptions. [Session runtime](SESSION_RUNTIME.md) |
| Broadcast input | in-progress | Visible terminal panes in an active tab can explicitly opt in. [Terminal runtime](TERMINAL.md) |
| Search and selection | in-progress | The native pane copies selected viewport text and jumps to literal matches across retained output. P05 exercised literal search and selected-text formatting. [Terminal runtime](TERMINAL.md) |
| Terminal hyperlinks | in-progress | The desktop pane previews OSC 8 HTTP and HTTPS destinations and opens them on request. [Terminal runtime](TERMINAL.md) |
| Shell integration and smart completion | in-progress | OSC 7 metadata parsing and OSC 133 prompt navigation are implemented. P05 exercised the same OSC 7 and 133 metadata. Shell-specific adapters and completion follow. [Terminal runtime](TERMINAL.md) |
| Session logging and recording | in-progress | Recording hooks expose scoped in-memory checkpoints and bounded output. P05 verifies in-memory replay and snapshots. Redaction and persistent storage follow. [Terminal runtime](TERMINAL.md) |
| SSH jump hosts and tunnels | in-progress | Pinned jump routes, local and remote TCP forwarding, SOCKS5 CONNECT. [Provider checks](SSH.md) |

## File operations

| Feature | Status | Notes |
|---|---|---|
| SFTP | in-progress | The desktop Files page browses saved SSH endpoints, queues uploads and downloads and supports folder creation, single-entry rename and confirmed batch deletion. Uploads require the OpenSSH hard-link extension. [File providers](FILES.md) |
| SCP | in-progress | Desktop Files queues single-file uploads and downloads from named local and remote paths over a verified SSH route. Remote uploads require atomic hard-link publication. [File providers](FILES.md#legacy-scp-transfers) |
| FTP / FTPS | in-progress | The Rust provider reads bounded ranges and `MLSD` pages over explicit FTPS or explicitly selected plain FTP. Explicit FTPS verifies the certificate and hostname before credentials. Uploads and saves wait for a server-specific no-overwrite operation. [File providers](FILES.md#ftp-and-explicit-ftps) |
| SMB | blocked | No published `smb` release resolves through released cryptography only. `smb` 0.13.0 pins `sspi` 0.23.1 on pre-release `rsa`/`pkcs1`/`picky` and also needs `kbkdf ^0.1.0-rc.1`, which has no stable release; older releases need pre-release `crypto-bigint`, `ed25519-dalek` or `picky`. Re-check when a published `smb` depends only on released cryptography. [Tracking issue](https://github.com/sagehou/termera/issues/63) · [File providers](FILES.md#dependency-and-verification) |
| WebDAV | in-progress | Desktop Files mounts a saved collection and offers browsing, preview, queued downloads, folder creation, single-entry rename, confirmed delete, uploads published with `MOVE`/`Overwrite: F`, and conditional saves with `If-Match`. A WsgiDAV loopback job exercises cancellation, conflicts, bounds and staging cleanup. Uploads cannot resume and save-over needs a strong entity tag. [File providers](FILES.md#webdav-browsing-and-mutations) |
| S3-compatible storage | in-progress | Desktop Files mounts a saved bucket prefix and offers browsing, preview, queued downloads, directory markers, create-only uploads, single-key deletion and conditional saves on deployments with verified PUT preconditions. Rename and empty-prefix deletion stay unavailable because a general-purpose bucket has no atomic no-overwrite move. Linux CI checks both conditional PUT headers on pinned MinIO. [File providers](FILES.md#s3-compatible-browsing-and-mutations) |
| Local filesystem | in-progress | Desktop Files supports rooted browsing, cancellable copy, folder creation and confirmed batch deletion. Linux and macOS provide no-overwrite rename. Android Files supports read-only browsing of a tree chosen through the system picker. [File providers](FILES.md) |
| WSL filesystem | planned | Windows follow-up |
| ZMODEM | in-progress | Explicitly armed batch receive and send in the terminal runtime, up to 1024 files per arm with 1 GiB per file. Receive publishes each file with no-overwrite into the open local folder, answers a file the sink will not open with `ZSKIP` and continues; send streams an ordered file list to a remote `rz` with CRC negotiation, `ZRPOS` restarts and `ZSKIP` handling. Both directions are offered from the native command palette with progress, cancellation and a completed-file count, and sending arms every regular file selected in the open local folder. The Linux fixtures exercise `sz` and `rz` from lrzsz with two files. User-selected resume offsets are pending. [ZMODEM receive](TERMINAL.md#zmodem-receive) · [ZMODEM send](TERMINAL.md#zmodem-send) |
| Dual-pane file manager | in-progress | The desktop shell browses a selected local root and one optional remote endpoint (SFTP, FTP/FTPS, WebDAV or S3). Desktop panes [filter and sort loaded names](FILES.md#desktop-directory-filter) independently with selection scoped to the results. Compact mode switches between available panes. [Native file workspace](NATIVE_SHELL.md#files) |
| Transfer queue | in-progress | Desktop settings support automatic numbering of listed conflicts and an explicit restart or resume policy. The native Transfers dock lists pending and interrupted jobs with individual removal or review in a 17-job queue. Desktop pane copies offer [Keep both](NATIVE_SHELL.md#files) for a conflicting filename. Desktop local copies and SFTP downloads can resume a retained partial in the current session. SFTP upload resume requires the server's `copy-data` extension. [File provider checks](FILES.md#resuming-an-interrupted-transfer) |
| Batch operations | in-progress | Desktop Files supports per-pane multiselect, queued copy/upload/download of regular files, and confirmed deletion of files or empty folders. [Native file workspace](NATIVE_SHELL.md#files) |
| Preview and editor | in-progress | Desktop and Android Files preview plain UTF-8 files up to 64 KiB. The [Web SFTP editor](FILES.md#docker-web-sftp) supports confirmed replacement and create-only copies. The desktop can publish draft copies at vacant names and save originals on supported local filesystems and SFTP servers. [Native file workspace](NATIVE_SHELL.md#files) |

## Remote desktop

| Feature | Status | Notes |
|---|---|---|
| RDP | in-progress | UI-independent TLS/NLA provider over `rdp-proto`: pinned certificate, bitmap frames, fast-path input, clipboard, Display Control resize and auto-reconnect. IronRDP 0.17 is rejected because it pins a pre-release `picky`; hosted xrdp interoperability remains pending. [Remote desktop](REMOTE_DESKTOP.md) |
| VNC | in-progress | UI-independent RFB provider over `vnc-rs`: `None`/`VncAuth`, Raw/CopyRect/ZRLE/TRLE, Latin-1 clipboard, resize, bounded reconnect. A hosted TigerVNC fixture exercises a real authenticated server. [Remote desktop](REMOTE_DESKTOP.md) |
| SPICE | blocked | Provider boundary records the missing approved native/pure-Rust provider, LGPL packaging, QEMU fixture and codec evidence. SPICE is not presented as usable. [Remote desktop](REMOTE_DESKTOP.md#spice) |
| X11 forwarding | in-progress | SSH `x11-req` with a fresh fake MIT magic cookie and a bounded local-display bridge. X11 needs an external X server; Android and Web are unsupported. [Remote desktop](REMOTE_DESKTOP.md#x11-forwarding) |

## Databases

| Database | Status | Notes |
|---|---|---|
| MySQL / MariaDB / TiDB | in-progress | MySQL-wire adapters implement validated profiles, positional binding, bounded streaming, cancellation through a second KILL QUERY session, transactions through SQL, read-only session mode and TLS. UI-independent schema navigation, typed transactions, safe row editing, query history, result grid and CSV/JSON transfer are implemented; the workbench UI is pending. [Database providers](DATABASES.md) |
| PostgreSQL / CockroachDB | in-progress | PostgreSQL-wire adapters implement validated profiles, positional binding, prepared streaming, cancellation, transactions, `RETURNING`, read-only session mode and TLS. UI-independent schema navigation, typed transactions, safe row editing, query history, result grid and CSV/JSON transfer are implemented; the workbench UI and complex result types are pending. [Database providers](DATABASES.md) |
| Oracle | validating | Independent OCI/driver, OS/architecture, license and fixture validation is required before a provider is registered. |
| SQL Server | validating | Independent TDS/driver, TLS, platform and fixture validation is required before a provider is registered. |
| SQLite | in-progress | Provider contract, validated profiles, checked parameter binding, bounded streaming, cancellation/timeouts, transactions through SQL, read-only mode, schema navigation, typed transactions, safe row editing, query history, result grid and CSV/JSON transfer are implemented. The workbench UI is pending. [Database providers](DATABASES.md) |
| ClickHouse | validating | Independent HTTP/native protocol, compression/TLS, cluster and type validation is required before a provider is registered. |
| rqlite | in-progress | HTTP SQL adapter implements positional parameters, bounded streaming, local cancellation, read-only query policy and error mapping. Hosted CI fixture is defined; the result is pending. [Database providers](DATABASES.md) |
| DM (Dameng) | validating | Vendor ODBC/driver ABI, OS/architecture, license and fixture validation is required. |
| GBase 8s | validating | Informix-compatible driver ABI, OS/architecture, vendor terms and fixture validation is required. |
| Redis | in-progress | RESP adapter implements one-command queries, typed results, bounded replies, read-only command policy, local cancellation and TLS. Hosted CI fixture is defined; the result is pending. [Database providers](DATABASES.md) |
| MongoDB | in-progress | OP_MSG/BSON adapter implements one-command queries, cursor streaming, write counts, read-only policy, SCRAM-SHA-256, local cancellation and TLS. Hosted CI fixture is defined; the result is pending. [Database providers](DATABASES.md) |
| Elasticsearch | in-progress | HTTP adapter implements request-body/request-line queries, hit and scalar results, bounded bodies, read-only policy, cancellation and TLS. Hosted CI fixture is defined; the result is pending. [Database providers](DATABASES.md) |

Database scope includes connection profiles, schema/tree navigation, query editor, result grid, pagination, safe row editing, transactions where supported, import/export, query history, and AI-assisted query generation. The provider framework, SQLite and network SQL adapters, native-command adapters, and UI-independent workbench services are in progress; the native/Web workbench views and independently validated engines are planned. Hosted results for the network engines are attached to the draft PR before merge.

## Containers and infrastructure

| Feature | Status | Notes |
|---|---|---|
| Kubernetes | in-progress | UI-independent adapter for kubeconfig contexts, namespaces, pods, deployments and services, bounded logs, exec over `v5.channel.k8s.io` (read-write profiles only), pod metrics, and confirmed restart/scale/delete actions. Hosted run [48021911631](https://github.com/sagehou/termera/actions/runs/48021911631) passed. [Container providers](CONTAINERS.md) |
| Docker | in-progress | Engine API adapter over a Unix socket or TLS TCP with version negotiation, listings, container inspection, statistics, bounded logs, exec (read-write profiles only), lifecycle actions, confirmation and audit. Hosted run [48021911631](https://github.com/sagehou/termera/actions/runs/48021911631) passed. [Container providers](CONTAINERS.md) |
| Podman | in-progress | Independent provider over the Docker-compatible Engine API served by `podman system service`, sharing Docker's API version window with its own engine identity. Hosted run [48021911631](https://github.com/sagehou/termera/actions/runs/48021911631) passed. [Container providers](CONTAINERS.md) |
| nerdctl / containerd | validating | containerd's gRPC API, namespace and content-store model, and per-OS socket fixtures are required before a provider is registered. [Container providers](CONTAINERS.md) |
| WSLC | validating | The Windows named-pipe transport, the WSLC service contract, and Windows hosted fixtures are required; the profile model refuses a WSLC endpoint until then. [Container providers](CONTAINERS.md) |
| Container logs, exec, images, metrics | in-progress | Bounded, cancellable log and exec streams, image and network listings, container statistics, and pod metrics. The native and Web container views are planned. [Container providers](CONTAINERS.md) |
| Host monitoring (CPU, memory, disk, network, processes, ports, interfaces) | in-progress | Linux adapter for CPU, memory, disks, interfaces, processes, ports, and systemd services. Sampling is rate-limited, demand-gated, owner-scoped, and bounded; the cached sample is removed when the last watch drops. Windows supports an overview of processor time, physical memory and network rates. macOS and Android adapters are planned. [Host operations](OPERATIONS.md) |
| Network and port scan | in-progress | Owner-authorized TCP reachability diagnostics with explicit target allowlists, deadlines, cancellation, bounded resolution, and audit. Broader discovery and port sweeps are planned. [Host operations](OPERATIONS.md) |
| Packet capture | validating | Permissions and platform differences are documented; no capture adapter or privileged helper is shipped in this increment. [Host operations](OPERATIONS.md#packet-capture-permissions-and-platform-differences) |
| Firewall management (firewalld / UFW) | in-progress | firewalld and UFW plans show the exact command vector and effect, require confirmation, expire, and run at most once. Linux command adapters and the recording-runner suite are implemented; privileged hosted mutation is planned. [Host operations](OPERATIONS.md) |
| Local network services | planned | Outside P24 |

Container scope includes provider profiles, resource trees, logs, exec, image and lifecycle actions, metrics, and confirmation with an audit history. The provider framework, Docker/Podman and Kubernetes adapters, and their bounded streams are in progress; the native/Web views, image pull/create, watch-based updates, and the containerd and WSLC adapters are planned. Hosted results for the runtime and cluster fixtures passed in run 48021911631 and are recorded in the container providers document.

P18 starts with the UI-independent host operations crate. The Linux monitor and authorized diagnostics are implemented with hosted unit, fixture, and loopback coverage on Linux, macOS, and Windows; firewalld and UFW plans are covered by a recording command runner. Hosted run [48036557605](https://github.com/sagehou/termera/actions/runs/48036557605) passed the Linux contracts and the Windows/macOS compatibility jobs, and [48036557765](https://github.com/sagehou/termera/actions/runs/48036557765) passed the workspace suite on Linux, macOS, and Windows. Privileged firewall mutation, packet capture, SSH tunnels, temporary services, and the remaining native/Web views are later increments. [Host operations](OPERATIONS.md)

## AI and extensibility

P20 starts with the UI-independent AI layer. Both provider protocols stream into one event model, tool calls are schema-validated and audited, mutations follow a configurable approval mode with single-use consent, the agent scope is limited to granted sessions and workspace roots, Skills and the prompt library are owner-scoped, and MCP client and server are covered by framed transport tests including authentication, permissions and cancellation. The server entry composes the service in `termera-server::assistant::Assistant`; the v1 contract and Web routes cover conversations, runs, events, approval decisions, cancellation and Skills, with host-side executor registration as the explicit boundary. Full cross-client provider settings, approvals and the executors that connect the catalog tools to the SSH, database, file, container and host adapters, remain later increments. Hosted run [48177527859](https://github.com/sagehou/termera/actions/runs/48177527859) passed the contracts job on Ubuntu and the compatibility jobs on Windows and macOS; [48177527777](https://github.com/sagehou/termera/actions/runs/48177527777) passed the workspace suite on Linux, Windows and macOS; [48125746779](https://github.com/sagehou/termera/actions/runs/48125746779) remains the last Web service build for the unchanged server entry. [AI integration](AI.md)

| Feature | Status |
|---|---|
| OpenAI-compatible provider | in-progress |
| Anthropic-compatible provider | in-progress |
| Multi-turn agent loop | in-progress |
| Server assistant entry (v1 and Web routes) | in-progress |
| Configurable command risk and confirmation policy | in-progress |
| MCP server | in-progress |
| MCP client | in-progress, [request cancellation regression](evidence/p24/README.md#p24a-cancellation-regression) at the Rust boundary |
| Skills and prompt library | in-progress |
| File attachments | in-progress, text context only; images pending |
| Natural-language database queries | planned |
| Multi-panel AI orchestration | planned |

## Productivity, data and UX

| Feature | Status | Notes |
|---|---|---|
| Connection groups, search, batch management | in-progress | Native groups and search, Web host and endpoint search. Batch management remains open. |
| Import/export and migration from common SSH clients | in-progress | P09 implements versioned, encryptable metadata archives. P21 adds archive version 2 with settings, version 1 compatibility, deterministic merge and credential-preserving replacement. External formats have a migration design. [Persistence contract](PERSISTENCE.md) · [Settings contract](SETTINGS.md) |
| Encrypted sync via Git, WebDAV, SFTP, S3, SMB | in-progress | UI-independent append-only revisions with age encryption, three-way merge, reported conflicts, resumable journal, and Git, WebDAV, SFTP and S3 transports. SMB is blocked by the released-crypto dependency in [#63](https://github.com/sagehou/termera/issues/63). Hosted checks exercise a local Git repository and loopback WebDAV, MinIO and OpenSSH servers. [Sync contract](SYNC.md) · [Hosted sync run](https://github.com/sagehou/termera/actions/runs/48107783634) |
| Themes, terminal themes, custom backgrounds | in-progress | Validated interface themes, built-in and custom ANSI terminal palettes with a 3:1 contrast floor, solid-colour and local image backgrounds, versioned migration, persistence and archive support. Native settings apply built-in palettes to live sessions and display imported palettes. Custom theme editors and background rendering are pending. [Settings contract](SETTINGS.md) |
| Custom keybindings | in-progress | Stable command ids, platform defaults, canonical chords, duplicate detection and versioned migration. The native and Web shortcut recorders are pending. [Settings contract](SETTINGS.md) |
| Internationalization: system/browser locale detection, explicit override, runtime switching, BCP 47/script-aware fallback, shared translation resources | in-progress | P10A covers shared catalogs, preference persistence and switching proofs. P21 adds a manifest-driven pipeline, a configurable per-message fallback locale, complete English, Simplified Chinese, Traditional Chinese and Japanese catalogs, partial German, French, Spanish, Brazilian Portuguese, Russian and Korean catalogs, and a catalog validator. [Interface language](I18N.md) |
| History, quick commands, notes, command send | planned | Mobile quick commands and history are P1. |
| Updater and signed releases | planned | P21 records the update-channel requirements: signed manifest and payload, explicit channel and digest, staged verification, anti-rollback and recoverable failure. P24H owns signing. Automatic updates are outside P0. P23 adds the operator procedure and records the missing signing identities. [Settings contract](SETTINGS.md#update-channel-requirements) · [Release procedure](RELEASE.md) |
| Third-party notices and Corresponding Source | in-progress | `THIRD_PARTY_NOTICES.md` is generated from `Cargo.lock` for all six inventory targets, and `tools/check_notices.py` fails in CI on unreviewed terms or a drifted file. The notices are not yet shipped with a binary and no build has been conveyed, so §4/§6 distribution obligations are still open. [License strategy](LICENSE_STRATEGY.md) · [P23 evidence](evidence/p23/README.md) |
| Multi-tenant Web deployment | in-progress | Operator-provisioned SSH profiles, owner-scoped sessions and an encrypted server vault. [Web service](WEB_SERVICE.md) |

A row is only `verified` when its acceptance tests run successfully on every platform claimed for that feature. [P24](evidence/p24/README.md) supersedes the historical [P23 build inventory](evidence/p23/README.md#platform-build-coverage) for release decisions.
