# SSH workspace alignment

The [UI standard](design/UI_STANDARD.md) defines the shared desktop and touch workspace. The [validation record](design/VALIDATION.md) links the hosted interaction tests and paired renderings.

## Shared SSH workflow

| Workflow | Slint desktop | Svelte Web |
|---|---|---|
| Find and open a connection | Search saved profiles and open the selected target. An unknown SSH host requires fingerprint confirmation before sign-in. | Search profiles provisioned by the operator. The operator provisions host trust before the profile is available. |
| Switch or leave a session | Switch between tabs or panes. Closing a tab leaves the live session in Activity. | Switch between tabs or use the phone session selector. Closing a tab leaves the live session in Activity. |
| Return to a session or end it | Reattach a detached session from Activity, or confirm ending the named session. | Reattach from Activity or after authenticating again on reload while the lease is valid. Ending the named session requires confirmation. |
| Read output and enter commands | VT grid, bounded history, find and selection, captured keys and clipboard input. The viewport updates the PTY size. | Bounded, scrollable text, find and copy, and a line input. A dropped stream can be reattached to the same session without resending commands. |
| Use a touch screen | The phone layout gives the terminal the full width, with a session selector and an explicit capture action. The touch key row has native input tests. | The phone layout gives the terminal the full width and has a session selector. Opening it leaves the input unfocused. |

Interactive VT rendering, PTY resize, the terminal key row, split panes and the session files dock are still pending on Web. Android still needs its SSH connector and device acceptance for the soft keyboard, system Back and accessibility. [Feature parity](FEATURE_PARITY.md) · [UI acceptance criteria](design/UI_STANDARD.md#验收记录)

## Native interaction model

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
| Saved SSH endpoints | Searchable table with protocol, account and endpoint columns. Profiles support groups, tags, favorites and editing. | Group management, color markers and batch actions |
| Host trust and authentication | Desktop SSH terminal and SFTP/SCP login verify host keys before sending credentials. | Native credential picker and additional authentication choices |
| Terminal tabs and splits | Tabs, nested splits, detach/reattach, bounded viewport, input capture, selection, search, links and broadcast over desktop PTY and SSH connectors. | Android connector and device validation |
| Files beside a session | Active-target SFTP entry, collapsible file dock, dual-pane browsing, preview/edit, multi-select, queued upload/download/copy, cancellation, retry and supported mutations | Session-authenticated SFTP and terminal-directory synchronization |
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

GitHub Actions captures Slint and Chromium from matching fixtures and runs the terminal and deployment tests. [Validation record](design/VALIDATION.md)
