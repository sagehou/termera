# Native SSH workspace alignment

This document tracks the native-shell workflow against common SSH workstation patterns and the public Motty feature set. It is an implementation inventory, not a claim of visual or feature parity. Termera keeps its own design and implementation.

## Interaction model

The native shell uses a persistent navigation rail and treats the terminal as the primary working surface. Saved targets open into tabs; each tab can contain split panes. File operations, activity and settings remain available without destroying session state.

- Connections are dense rows rather than cards. Search matches profile names, endpoints and protocols without changing profile identity.
- A selected connection exposes only its supported actions.
- Workspace tabs and session actions share one strip. Terminal content occupies the remaining area.
- **Open files** in a workspace resolves the active pane's connection and opens that target's remote-login form. Local and non-file targets open the local Files workspace instead.
- Activity retains detached sessions and provides reattach and confirmed end-session actions.
- At compact widths, nonessential connection columns disappear and workspace actions remain scrollable. Session lifetime is independent of these views.

## Capability alignment

| Workflow | Native-shell state | Next required work |
|---|---|---|
| Saved SSH endpoints | Searchable table, protocol/account/endpoint columns and saved SSH username | Groups, tags, color markers, editing and batch actions |
| Host trust and authentication | SFTP/SCP login verifies host keys before credentials and keeps typed secrets in memory | Connect the same trust and authentication flow to terminal sessions; add agent, key and keyboard-interactive choices |
| Terminal tabs and splits | Tabs, nested splits, detach/reattach, bounded viewport, input capture, selection, search, links and broadcast are present; the `terminal` feature currently uses preview transports | Wire production local-shell and authenticated SSH connectors before calling the native terminal production-ready |
| Files beside a session | Active-target SFTP entry, dual-pane browsing, preview/edit, multi-select, queued upload/download/copy, cancellation, retry and supported mutations | Add an attached collapsible file pane and terminal-directory synchronization |
| Transfer center | Files exposes queue progress, cancellation, retry and retained partial state | Add an aggregate transfer-history view across targets |
| Session activity | Dense active/detached rows with reattach and end-session actions | Add transfer, query and tool-execution records through the existing operation model |
| Port forwarding | SSH local, remote and SOCKS5 support exists behind Rust interfaces | Native rule table, explicit start/stop and owner/target presentation |
| Monitoring | Linux host monitoring exists in `termera-ops` with bounded, owner-scoped watches | Native current-target panel and other platform adapters |
| Credentials | Secure-store abstractions and owner-scoped secret references exist | Native credential picker/editor and host authentication choices |
| Remote desktop | RDP/VNC/SPICE/X11 capabilities remain platform- and feature-specific | Complete native frame/input integration and target trust flows before exposing general availability |
| AI assistant | Provider, agent, approval, audit and MCP core contracts exist | Native conversation panel and explicitly scoped terminal/file executors |
| Settings | Language, persisted system/light/dark interface theme, legal notices and persisted preferences | Terminal ANSI appearance, keybindings, provider and permission editors |

## Delivery boundaries

Do not add menu items that only imitate an unavailable feature. Expose a workflow when its native service path, cancellation, errors and acceptance tests are present. The feature-parity matrix remains authoritative for protocol and platform status.

Validation for this UI increment is delegated to CI or an explicit maintainer-run build. The 2026-12-09 source state could not be run under the no-local-build constraint; see [the validation record](design/VALIDATION.md). Concept images are not runtime evidence.
