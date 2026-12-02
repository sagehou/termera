# Roadmap

Work is ordered by dependency. Issues are numbered in the same order. The roadmap is capability-based, not calendar-based.

## M0 — Foundations and risk retirement

- Product, architecture, security, and compatibility specifications.
- Slint native app proof on Windows, macOS, Linux, Android.
- Ghostty VT adapter proof, terminal protocol matrix, license and packaging review.
- Rust workspace, CI, formatting, linting, test infrastructure.
- Memory/performance baselines and repeatable benchmark harness.
- Web service skeleton and Svelte client proof.

**Exit:** all critical platform, licensing, terminal, and packaging risks are documented with go/no-go decisions.

## M1 — Core application

- Domain model, event model, session lifecycle and bounded streaming.
- SQLite persistence, secret abstraction, encryption and migration framework.
- Connection manager and secure settings.
- Native application shell, navigation, workspace, tabs and split panes.
- Logging, diagnostics, accessibility and localization foundation.

**Exit:** a stable native shell can manage multiple mock and real sessions without UI-owned network resources.

## M2 — Terminal and remote access

- SSH, authentication, host-key verification, jump hosts and tunnels.
- Ghostty terminal rendering, input, IME, selection, search and clipboard.
- Local shell, serial, Telnet, Raw TCP, Mosh and WSL.
- Session recording, logging, smart completion and shell integration.

**Exit:** terminal compatibility suite passes; session lifecycle and reconnect tests pass.

## M3 — Files and remote desktop

- Local, SFTP, SCP, FTP/FTPS, SMB, WebDAV, S3.
- Dual-pane file workflows, batch transfer, progress, resume, preview and editor.
- ZMODEM integration.
- RDP, VNC, SPICE and X11 forwarding.

**Exit:** protocol-specific interoperability and large-transfer tests pass.

## M4 — Data and infrastructure

- Database drivers and common query/result workflows.
- Docker, Podman, nerdctl and Kubernetes.
- Host monitoring, network toolbox, packet capture and firewall operations.

**Exit:** provider compatibility matrix and destructive-action safety tests pass.

## M5 — AI and collaboration

- OpenAI/Anthropic-compatible providers.
- Agent loop, tool policy, confirmation UI, Skills and prompt library.
- MCP server/client and attachments.
- Multi-panel orchestration and natural-language database queries.

**Exit:** security review passes; tool execution is auditable and bounded.

## M6 — Web, sync and release

- Rust server API, authentication, tenant isolation and Svelte client.
- Encrypted sync and configuration migration.
- Packaging, signing, updater, release automation and documentation.
- Performance, memory, reliability, accessibility and security regression.

**Exit:** supported platform builds and feature matrix are verified; release checklist is complete.
