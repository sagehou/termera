# Feature parity matrix

This is a scope and acceptance inventory based on the public uniTerm README and roadmap. It is a feature reference, not a design specification. Every row requires implementation evidence and tests before being marked complete.

Status: `planned`, `validating`, `in-progress`, `verified`, or `deferred`.

## Platform support policy

Feature parity is not assumed across all platforms. See [PLATFORM_CAPABILITIES.md](PLATFORM_CAPABILITIES.md) for the capability-by-platform matrix and limitations. A platform feature is only marked verified after platform-specific acceptance tests pass.

[Slint native proof](evidence/m0/slint/README.md) tracks windowing, input and rendering evidence for the native client before production UI work.

## Platforms

| Capability | Target | Status |
|---|---|---|
| Windows x64 / ARM64 | Desktop | planned |
| macOS Apple Silicon / Intel | Desktop | planned |
| Linux x64 / ARM64 | Desktop | planned |
| Android | Mobile | planned |
| Docker Web | Server + browser | planned |
| iOS / HarmonyOS | Future evaluation | deferred |

## Terminal and sessions

| Feature | Status | Notes |
|---|---|---|
| SSH | planned | Auth methods, host keys, jump hosts, agent forwarding, tunnels |
| Telnet | planned | Legacy device support |
| Mosh | validating | UDP transport and roaming behavior |
| Raw TCP | planned | Raw byte stream |
| Serial | validating | Platform device access and configuration |
| Local shells | planned | PowerShell, CMD, bash, zsh, etc. |
| VT terminal state and input encoding | validating | Pinned Ghostty adapter, protocol fixtures and Slint viewport proof. [P05 evidence](evidence/m0/ghostty/README.md) |
| Inline terminal images | validating | Kitty raw RGB placement demonstrated. Slint image composition, Sixel and iTerm2 image rendering are deferred. [Protocol results](evidence/m0/ghostty/README.md#protocol-results) |
| WSL | planned | Windows only |
| Workspace tabs and arbitrary split panes | planned | Independent session lifecycle |
| Broadcast input | planned | Explicit target selection and safety |
| Search and selection | validating | Literal search and selected-text formatting exercised in P05 |
| Shell integration and smart completion | planned | OSC 7 and 133 metadata exercised in P05. Shell-specific adapters and completion follow. |
| Session logging and recording | planned | P05 verifies in-memory replay and snapshots. Redaction and persistent storage follow. |
| SSH jump hosts and tunnels | planned | Local, remote, dynamic forwarding |

## File operations

| Feature | Status |
|---|---|
| SFTP / SCP | planned |
| FTP / FTPS | planned |
| SMB | validating |
| WebDAV | planned |
| S3-compatible storage | planned |
| Local filesystem | planned |
| WSL filesystem | planned |
| ZMODEM | validating |
| Dual-pane file manager, batch operations, preview and editor | planned |

## Remote desktop

| Feature | Status | Notes |
|---|---|---|
| RDP | validating | IronRDP candidate for native frame and input integration |
| VNC | validating | P06 verifies a local TigerVNC frame stream with pointer, keyboard, clipboard, resize and reconnect. [Proof results](evidence/m0/remote-desktop/README.md) |
| SPICE | validating | Evaluate spice-gtk display and input channels and target packaging |
| X11 forwarding | validating | Separate SSH channel and platform display integration |

## Databases

| Database | Status |
|---|---|
| MySQL / MariaDB / TiDB | planned |
| PostgreSQL / CockroachDB | planned |
| Oracle | validating |
| SQL Server | validating |
| SQLite | planned |
| ClickHouse | validating |
| rqlite | planned |
| DM (Dameng) | validating |
| GBase 8s | validating |
| Redis | planned |
| MongoDB | planned |
| Elasticsearch | planned |

Database scope includes connection profiles, schema/tree navigation, query editor, result grid, pagination, safe row editing, transactions where supported, import/export, query history, and AI-assisted query generation.

## Containers and infrastructure

| Feature | Status |
|---|---|
| Kubernetes | planned |
| Docker | planned |
| Podman | planned |
| nerdctl / containerd | planned |
| WSLC | validating |
| Container logs, exec, images, metrics | planned |
| Host monitoring (CPU, memory, disk, network, processes, ports, interfaces) | planned |
| Network and port scan | planned |
| Packet capture | validating |
| Firewall management (firewalld / UFW) | planned |
| Local network services | planned |

## AI and extensibility

| Feature | Status |
|---|---|
| OpenAI-compatible provider | planned |
| Anthropic-compatible provider | planned |
| Multi-turn agent loop | planned |
| Configurable command risk and confirmation policy | planned |
| MCP server | planned |
| MCP client | planned |
| Skills and prompt library | planned |
| File attachments | planned |
| Natural-language database queries | planned |
| Multi-panel AI orchestration | planned |

## Productivity, data and UX

| Feature | Status |
|---|---|
| Connection groups, search, batch management | planned |
| Import/export and migration from common SSH clients | planned |
| Encrypted sync via Git, WebDAV, SFTP, S3, SMB | planned |
| Themes, terminal themes, custom backgrounds | planned |
| Custom keybindings | planned |
| Internationalization: system/browser locale detection, explicit override, runtime switching, BCP 47/script-aware fallback, shared translation resources | planned | Initial complete UI locales: English and Simplified Chinese; additional locales added through the same workflow |
| History, quick commands, notes, command send | planned |
| Updater and signed releases | planned |
| Multi-tenant Web deployment | planned |

A row is only `verified` when its acceptance tests run successfully on every platform claimed for that feature.
