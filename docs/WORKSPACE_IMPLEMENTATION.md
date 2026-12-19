# Approved workspace implementation

Tracking: [#94](https://github.com/sagehou/termera/issues/94), part of #79.
Independent acceptance remains #81 (Windows), #83 (Android), #85 (AI) and #86 (common candidate). This sequence does not change the existing distribution or authorization requirements.

## User experience contract

1. Settings opens its own page from the lower-left of a desktop workbench. Account authorization and visible scope are explicit. Settings pages group language/theme, terminal defaults, transfer policy, AI registry and credentials/trust/diagnostics; expose an editable setting only if the current client can persist or apply it. Credentials are never preferences.
2. Desktop terminal stays at the center. Files, Transfers and AI are right-side views with their own rounded boundaries. The Files pane is not a terminal toolbar row or an all-window modal. Closing a panel closes its view, not its work. Android may use an alternate surface; the terminal keeps one compact header, and correct OS IME behavior takes precedence over parity of desktop decorations.
3. A connection profile, authenticated transport session, visible pane and AI conversation are separate. Two SSH sessions with the same profile are not interchangeable. Closing a view does not close the remote session. Changing active terminals must not change an AI conversation's bound identity or pending context. Each AI chat retains its own draft, model selection, context and operation state. Suggestions never autonomously enter the terminal. Do not reuse approvals across targets, connection generations or users.

## Implement in reviewable slices

| Slice | Production surface | Evidence required |
| --- | --- | --- |
| 1. Web shell and Files | Dedicated Settings, real terminal preferences, right Files/Transfers panel, per-profile current folder and workspace-scoped upload/download state. | Build, localization policy, browser unit/interaction tests plus HTTPS/WSS deployment fixture over OpenSSH. Pause an upload, visit B, return to A and compare the download SHA/bytes. Separately verify cancellation without completing the upload. |
| 2. Windows settings and presentation | Dedicated grouped Slint Settings, existing focus return, live/persisted supported preferences and original rounded panels. | Software render, Windows shell CI; export support as proven by target (installed acceptance remains #86). |
| 3. Android shell and SSH | No persistent session tabs/status row; preserve scoped files and existing touch behavior; only attach a verified auth/SSH/PTY build. | Android target smoke over disposable fixture, ARM64 APK, physical input/IME, interruptions, no accidental replay. Keep preview capabilities disabled if the backend is absent. |
| 4. AI conversations | Transport-backed model configuration and explicit exact SSH session binding. Separate browser and native routes; start with text response, cancellation and no tool. | A#1/A#2 on the same profile, two users, revoke or end SSH, reject cross-binding and stale requests, no terminal/network side effects outside the requested model operation, validated limits. Later approval and explicit bounded read-only context are separately reviewed under #85. |
| 5. Broader workbench features | Infrastructure #84, portable preferences, multi-file operations and supported resume, with documented platform differences. | Hot path/large data checks and distinct recovery/permission scenarios. Do not count a core service or sketch as a finished client. |

## First Web implementation limits

- Browser preferences are bounded, local to the current origin and browser profile, and contain no credentials or connection identifiers. Terminal font is 11–22 px, history 300/750/1500 lines, cursor blink is optional and the cursor can be a block, bar or underline. Graphite, Midnight and Paper palettes preview in Settings and apply to open and future VTs. Do not silently turn these into cloud-synced policy. Transfer policy is informational while the server enforces one operation per operator and a 4 MiB per-file cap.
- File state is scoped to one authenticated workspace instance and an authorized profile. Changing the right panel, the route, or the active terminal is not cancellation. Logout, key/owner change, removed profile and component teardown dispose it. Server-side permissions still apply to every request. Completed download means handed to the browser, not written to disk. This is not a persistent queue after a window closes, automatic resume, multi-file or cross-host transfer.
- Shared settings categories without wired implementation are not exposed as clickable controls. Draft PRs and hosted checks do not substitute for installed Windows/physical Android, operator sign-off, or releases.
