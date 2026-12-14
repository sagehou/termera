# Roadmap

## P24 — First Production Release

[Milestone](https://github.com/sagehou/termera/milestone/1) · [Tracker](https://github.com/sagehou/termera/issues/79) · [Audit](evidence/p24/README.md) · [Dependency map](EXECUTION_ORDER.md)

1. Resolve shared safety defects. Integrate Windows x64 first, Docker Web and Android ARM64 in parallel where independent.
2. Deliver database and infrastructure workflows on Windows and Web, plus scoped AI assistance across the three clients.
3. Accept real workflows, resource baselines and recovery. Release signed artifacts with source and notices after owner approval.

The [P0 matrix](PLATFORM_CAPABILITIES.md) governs this release. P1 and P2 remain follow-ups. Keep compatibility code and tests. The M0–M6 sections record the original program and its broader ambitions, including goals still open after P23.

## M0 — Engineering foundations and risk retirement

- P01–P06: engineering bootstrap, dependency/license review, benchmark harness and rehearsal, Slint, Ghostty VT, and remote-desktop rendering proofs.
- P07–P09: Rust workspace, session lifecycle, and persistence can progress while independent M0 proofs are running.
- P10A: shared locale detection and translation foundation.
- P10B: product UX specification and platform capability matrix; starts in parallel with P01.
- P10: native shell implementation follows these shared foundations.
- P10: Native shell integrates the locale service and supports runtime language switching.
- P13: shared Rust Core + Svelte + Docker Web proof can proceed once the core session interfaces exist.

P01 engineering bootstrap and P10B product UX specification start in parallel. M0 is evidence-driven, but **not a global development freeze**. Independent Rust core work can begin after P01. Production adoption of a particular UI, terminal, or remote-desktop implementation waits only for its relevant proof and licensing decision.

**Exit:** all critical decisions have reproducible evidence or a documented fallback. A failure in one optional protocol/platform must not block unrelated product work.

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

[P23](evidence/p23/README.md) closed with a readiness inventory. [P24 release gates](RELEASE.md) carry forward applicable work.
