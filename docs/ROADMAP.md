# Roadmap

Work is ordered by dependency. Issues are numbered in the same order. The roadmap is capability-based, not calendar-based.

## M0 — Engineering gate: feasibility, evidence, and risk retirement

M0 is complete only when every critical architectural assumption has reproducible evidence and an explicit go/no-go decision. A compiling demo alone is not sufficient.

| Workstream | Issue | Required evidence |
|---|---:|---|
| Governance, pinned toolchain, CI | #1 | Required checks run on PRs; build matrix and artifact retention work |
| Dependency, license, supply-chain review | #2 | SBOM/license inventory, Slint license decision, native dependency and platform matrix |
| Slint native UI proof | #3 | Real workspace interaction, IME, accessibility, virtualization and target platform builds |
| Ghostty VT proof | #4 | Version-pinned C ABI adapter, terminal fixture matrix, rendering proof, packaging and performance |
| Reference performance baseline | #21 | Repeatable uniTerm baseline and Termera proof measurements on fixed hardware |
| Remote desktop rendering feasibility | #22 | RDP/VNC/SPICE/X11 integration decisions with at least one rendering/input proof per viable protocol |
| Web service architecture proof | #23 | Rust service + Svelte client + WebSocket session proof in Docker, with security boundaries documented |

### M0 rules

- Do not start broad feature implementation while a critical UI, terminal, license, or platform blocker remains unresolved.
- Pin exact versions and build tools for every native dependency. Do not ship unreleased or moving-branch dependencies.
- Compare performance using equivalent workloads and the full process tree. Do not adopt targets from vendor benchmark claims.
- Any feature that cannot be validated must have a documented fallback, scope decision, and impact on the feature parity matrix.
- All decisions must be recorded in `docs/DECISIONS.md`; test evidence and benchmark reports must be committed under `docs/evidence/m0/`.

**M0 exit:** Slint licensing and platform support are cleared; the terminal engine passes the agreed compatibility gate or has an approved fallback; Web and remote-desktop integration paths are proven; reproducible performance baselines exist; all critical risks have owners and decisions. Only then is M1 authorized.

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

- Production Rust server API, authentication, tenant isolation and Svelte client.
- Encrypted sync and configuration migration.
- Packaging, signing, updater, release automation and documentation.
- Performance, memory, reliability, accessibility and security regression.

**Exit:** supported platform builds and feature matrix are verified; release checklist is complete.
